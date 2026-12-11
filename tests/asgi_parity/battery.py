# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Runs scenarios in subprocesses (one per side) against an OTLP sink; returns what they exported.

Side 0 is always the stock instrumentation (the oracle); side 1 is ``RUSTOTEL_ASGI_TARGET`` (default
``rustotel``). ``RUSTOTEL_ASGI_TARGET=stock`` therefore compares stock against stock: it proves the
normaliser and the apps are deterministic.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import Future, ThreadPoolExecutor
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "parity"))  # sink.py, harness.py

import harness  # noqa: E402
from sink import Sink, decode_request  # noqa: E402

from . import matrix

HERE = Path(__file__).resolve().parent
TESTS = HERE.parent
CPUSET = os.environ.get("ASGI_PARITY_CPUSET", "14-19")
JOBS = int(os.environ.get("ASGI_PARITY_JOBS", "4"))
SIDES = ("stock", "ours")


def targets() -> tuple[str, str]:
    return "stock", os.environ.get("RUSTOTEL_ASGI_TARGET", "rustotel")


def process_env(target: str, extra: dict[str, str]) -> dict[str, str]:
    """Clean environment. The stock side must not see the rustotel package at all (see
    ``harness.base_env``); both see the ``asgi_parity`` package through ``tests/``."""
    env = harness.base_env(extra, side="stock" if target == "stock" else "rustotel")
    env["PYTHONPATH"] = f"{harness.PYDIR}:{TESTS}" if target != "stock" else str(TESTS)
    env["RUSTOTEL_ASGI_TARGET"] = target
    env["PYTHONHASHSEED"] = (
        "0"  # Route.methods is a set: the Allow header order would follow the hash seed
    )
    env["OTEL_EXPORTER_OTLP_PROTOCOL"] = (
        "http/protobuf"  # the sink speaks HTTP; gRPC may be the default
    )
    env["OTEL_BSP_MAX_QUEUE_SIZE"] = "100000"  # nothing may be dropped: only flush/shutdown export
    env.setdefault("OTEL_SERVICE_NAME", "asgi-parity")
    return env


def command(*argv: str) -> list[str]:
    taskset = shutil.which("taskset")
    prefix = [taskset, "-c", CPUSET] if taskset and CPUSET else []
    return [*prefix, harness.VENV_PY, *argv]


@dataclass
class SideRun:
    target: str
    name: str
    result: dict[str, Any]
    requests: list[Any]
    stderr: str = ""
    elapsed: float = 0.0
    decoded: list[dict[str, Any]] = field(default_factory=list)

    def __post_init__(self) -> None:
        self.decoded = [decode_request(r.body) for r in self.requests]


def run_in_process(target: str, scenario: matrix.Scenario, timeout: float = 300) -> SideRun:
    started = time.monotonic()
    with Sink() as sink, tempfile.TemporaryDirectory(prefix="asgi-parity-", dir="/tmp") as tmp:
        out = os.path.join(tmp, "out.json")
        env = process_env(
            target,
            {
                "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT": sink.traces_endpoint,
                **({"OTEL_SEMCONV_STABILITY_OPT_IN": scenario.semconv} if scenario.semconv else {}),
                **scenario.env,
            },
        )
        proc = subprocess.run(
            command("-m", "asgi_parity.driver", scenario.name, out),
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
            cwd=TESTS,
        )
        if os.path.exists(out):
            result = json.loads(Path(out).read_text())
        else:
            result = {"error": f"driver crashed rc={proc.returncode}\n{proc.stderr[-3000:]}"}
        return SideRun(
            target, scenario.name, result, sink.requests, proc.stderr, time.monotonic() - started
        )


class Battery:
    """Memoised, parallel runs: ``pair(name)`` returns ``(stock_run, ours_run)``."""

    def __init__(self, jobs: int = JOBS) -> None:
        self._pool = ThreadPoolExecutor(max_workers=jobs, thread_name_prefix="asgi-parity")
        self._futures: dict[tuple[str, str, int], Future[SideRun]] = {}
        self._lock = threading.Lock()

    def submit(self, name: str) -> None:
        for index, target in enumerate(targets()):
            key = (name, target, index)
            with self._lock:
                if key not in self._futures:
                    self._futures[key] = self._pool.submit(
                        run_in_process, target, matrix.SCENARIOS[name]
                    )

    def pair(self, name: str) -> tuple[SideRun, SideRun]:
        self.submit(name)
        return tuple(self._futures[(name, t, i)].result() for i, t in enumerate(targets()))  # type: ignore[return-value]


# --------------------------------------------------------------------------- real uvicorn


def _listen_socket() -> socket.socket:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    s.listen(128)
    s.set_inheritable(True)
    return s


def trace_id_hex(ordinal: int) -> str:
    return f"{(ordinal << 96) | 0xCAFE:032x}"


def run_uvicorn(target: str, scn: matrix.ServerScenario, timeout: float = 120) -> SideRun:
    """``opentelemetry-instrument uvicorn asgi_parity.uvicorn_app:app`` (the console script, never
    ``python -m uvicorn``), a few requests over a socket, then SIGINT so everything is flushed."""
    import http.client

    venv_bin = Path(harness.VENV_PY).parent
    lsock = _listen_socket()
    port = lsock.getsockname()[1]
    started = time.monotonic()
    with Sink() as sink:
        env = process_env(
            target,
            {
                "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT": sink.traces_endpoint,
                "OTEL_TRACES_EXPORTER": "otlp",
                "OTEL_EXPORTER_OTLP_PROTOCOL": "http/protobuf",
                "OTEL_METRICS_EXPORTER": "none",
                "OTEL_LOGS_EXPORTER": "none",
                "OTEL_BSP_SCHEDULE_DELAY": "200",
                "OTEL_RESOURCE_ATTRIBUTES": "deployment.environment=parity",
                "PARITY_APP": scn.app,
                "PATH": f"{venv_bin}:{os.environ.get('PATH', '')}",
                **scn.env,
            },
        )
        if target != "stock":
            env.update(OTEL_PYTHON_CONFIGURATOR="rustotel", OTEL_PYTHON_TRACER_PROVIDER="rustotel")
        cmd = [
            str(venv_bin / "opentelemetry-instrument"),
            str(venv_bin / "uvicorn"),
            "asgi_parity.uvicorn_app:app",
            "--fd",
            str(lsock.fileno()),
            "--log-level",
            "warning",
            "--no-access-log",
            *scn.uvicorn_args,
        ]
        taskset = shutil.which("taskset")
        if taskset and CPUSET:
            cmd = [taskset, "-c", CPUSET, *cmd]
        proc = subprocess.Popen(
            cmd,
            env=env,
            cwd=TESTS,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            pass_fds=[lsock.fileno()],
        )
        responses: list[dict[str, Any]] = []
        try:
            for ordinal, (method, path, headers, body) in enumerate(
                matrix.SERVER_REQUESTS, start=1
            ):
                tp = f"00-{trace_id_hex(ordinal)}-b7ad6b7169203331-01"
                hdrs = {
                    "user-agent": "parity-client/1",
                    "accept": "*/*",
                    "traceparent": tp,
                    **headers,
                }
                if method == "WS":
                    responses.append(_ws_request(port, ordinal, path, tp))
                    continue
                conn = http.client.HTTPConnection(
                    "127.0.0.1", port, timeout=90
                )  # first one waits in the backlog
                conn.request(method, path, body=body, headers=hdrs)
                resp = conn.getresponse()
                data = resp.read()
                responses.append(
                    {
                        "ordinal": ordinal,
                        "id": f"{method} {path}",
                        "method": method,
                        "target": path,
                        "status": resp.status,
                        "headers": [
                            [k, _mask(k, v)]
                            for k, v in resp.getheaders()
                            if k.lower() not in ("date", "server")
                        ],
                        "body": data.decode("utf-8", "replace")[:200],
                        "body_len": len(data),
                    }
                )
                conn.close()
            time.sleep(0.5)
            proc.send_signal(signal.SIGINT)
            try:
                out, _ = proc.communicate(timeout=60)
            except subprocess.TimeoutExpired:
                proc.kill()
                out, _ = proc.communicate()
        finally:
            if proc.poll() is None:
                proc.kill()
            lsock.close()
        result = {
            "target": target,
            "scenario": scn.name,
            "responses": responses,
            "server_output": out,
        }
        return SideRun(target, scn.name, result, sink.requests, out, time.monotonic() - started)


def _mask(name: str, value: str) -> str:
    """The probe header carries the server span id (random under a real server: ids are not seeded);
    redirects carry the ephemeral port."""
    if name.lower() == "x-probe-span":
        return re.sub(r"^[0-9a-f]{16};", "<span-id>;", value)
    if name.lower() in ("etag", "last-modified"):  # mtime of the checkout, see driver.mask_header
        return "<file-validator>"
    return re.sub(r"127\.0\.0\.1:\d+", "127.0.0.1:<port>", value)


def _ws_request(port: int, ordinal: int, path: str, traceparent: str) -> dict[str, Any]:
    from websockets.sync.client import connect

    got: list[str] = []
    with connect(
        f"ws://127.0.0.1:{port}{path}",
        additional_headers={"traceparent": traceparent},
        open_timeout=60,
    ) as ws:
        ws.send("hello")
        got.append(str(ws.recv(timeout=30)))
        ws.send("bye")
        try:
            ws.recv(timeout=30)
        except Exception as exc:  # noqa: BLE001 - the server closes the socket: ConnectionClosed
            got.append(type(exc).__name__)
    return {"ordinal": ordinal, "id": f"WS {path}", "method": "WS", "target": path, "messages": got}


def server_errors(output: str) -> list[str]:
    """Exception lines of the server output (the routes' own failures; others are findings)."""
    return sorted(
        set(re.findall(r"^[\w.]+(?:Error|Exception|Warning|Disconnect): .*$", output, re.M))
    )


_IMPORT_ERROR: dict[str, str | None] = {}


def target_import_error(target: str) -> str | None:
    """None when ``target``'s instrumentation imports in a clean interpreter, else why not."""
    if target == "stock":
        return None
    if target not in _IMPORT_ERROR:
        code = (
            "import rustotel, rustotel.instrumentation.asgi, "
            "rustotel.instrumentation.fastapi, rustotel.instrumentation.starlette"
        )
        proc = subprocess.run(
            [harness.VENV_PY, "-c", code],
            env=process_env(target, {}),
            capture_output=True,
            text=True,
            timeout=120,
        )
        _IMPORT_ERROR[target] = (
            None
            if proc.returncode == 0
            else (proc.stderr.strip().splitlines() or ["import failed"])[-1]
        )
    return _IMPORT_ERROR[target]
