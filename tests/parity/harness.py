# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Harness: run scenarios in subprocesses against the sink, normalise and compare decoded requests."""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import time
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

from sink import Captured, Sink, any_value, decode_request

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
# Interpreter of both sides (needs opentelemetry-sdk, the OTLP exporter, the instrumentations and
# `opentelemetry-instrument` next to it): `$PARITY_PYTHON`, else the interpreter running pytest.
VENV_PY = os.environ.get("PARITY_PYTHON", sys.executable)

PYDIR = os.environ.get("ROTEL_PYDIR", str(REPO / "python"))  # dir holding the `rustotel` package (+ _native.abi3.so)
CLEAN_ENV_DROP = re.compile(r"^(OTEL_|PYTHONPATH$|PYTHONSTARTUP$)")


def base_env(extra: dict[str, str] | None = None, side: str | None = None) -> dict[str, str]:
    """Clean env. The stock side must NOT see the rustotel package on sys.path: its dist-info registers an
    `opentelemetry_configurator` entry point and `opentelemetry-instrument` loads the first configurator found."""
    env = {k: v for k, v in os.environ.items() if not CLEAN_ENV_DROP.match(k)}
    env["PYTHONPATH"] = f"{PYDIR}:{HERE}" if side != "stock" else str(HERE)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["TMPDIR"] = "/tmp"
    env["OTEL_BSP_SCHEDULE_DELAY"] = "60000"  # only force_flush/shutdown export: one deterministic drain
    env["OTEL_EXPORTER_OTLP_TRACES_TIMEOUT"] = "10"
    env["OTEL_PYTHON_LOG_CORRELATION"] = "false"
    if extra:
        env.update(extra)
    return env


def rustotel_importable() -> str | None:
    """None when `import rustotel` works, else the error text."""
    r = subprocess.run(
        [VENV_PY, "-c", "import rustotel, sys; print(rustotel.__file__)"],
        env=base_env(), capture_output=True, text=True, timeout=60,
    )
    return None if r.returncode == 0 else (r.stderr.strip().splitlines() or ["import failed"])[-1]


@dataclass
class Run:
    side: str
    scenario: str
    result: dict
    requests: list[Captured]
    stderr: str = ""

    @property
    def decoded(self) -> list[dict]:
        return [decode_request(r.body) for r in self.requests]

    def spans(self) -> list[tuple[dict, dict, dict]]:
        """(resource_spans, scope_spans, span) in export order across all requests."""
        out = []
        for d in self.decoded:
            for rs in d.get("resource_spans", []):
                for ss in rs.get("scope_spans", []):
                    for sp in ss.get("spans", []):
                        out.append((rs, ss, sp))
        return out


def run_scenario(side: str, name: str, scenario_env: dict[str, str], *, timeout: float = 120, statuses: tuple = (), sink_down: bool = False, extra_env: dict[str, str] | None = None) -> Run:
    with Sink() as sink, tempfile.TemporaryDirectory(prefix="parity-", dir="/tmp") as tmp:
        sink.queue_statuses(*statuses)
        t_start = time.monotonic()
        out = os.path.join(tmp, "out.json")
        endpoint = "http://127.0.0.1:9/v1/traces" if sink_down else sink.traces_endpoint  # port 9 (discard): refused
        env = base_env({"OTEL_EXPORTER_OTLP_TRACES_ENDPOINT": endpoint, **scenario_env, **{k: v.replace("{sink}", sink.endpoint) for k, v in (extra_env or {}).items()}}, side)
        proc = subprocess.run(
            [VENV_PY, str(HERE / "runner.py"), side, name, out], env=env, capture_output=True, text=True, timeout=timeout
        )
        if not os.path.exists(out):
            result = {"error": f"runner crashed rc={proc.returncode}\n{proc.stderr[-3000:]}"}
        else:
            result = json.loads(Path(out).read_text())
        # the exporter is synchronous on shutdown: everything has arrived by now
        result["elapsed_s"] = time.monotonic() - t_start
        return Run(side, name, result, sink.requests, proc.stderr)


_CACHE: dict[tuple[str, str], Run] = {}


def cached_run(side: str, sc) -> Run:
    key = (side, sc.name)
    if key not in _CACHE:
        _CACHE[key] = run_scenario(side, sc.name, sc.env)
    return _CACHE[key]


# ---------------------------------------------------------------------------------- normalisation

RANDOM_RESOURCE_KEYS = {"service.instance.id", "process.pid", "process.runtime.version", "host.name", "process.owner"}
ID_KEYS = {"trace_id": "T", "span_id": "S", "parent_span_id": "S"}
TIME_KEYS = {"start_time_unix_nano", "end_time_unix_nano", "time_unix_nano", "observed_time_unix_nano"}
_ADDR = re.compile(r"0x[0-9a-fA-F]{6,}")
PORT_KEYS = {"server.port", "net.peer.port", "http.port", "client.port", "network.peer.port", "net.host.port", "net.sock.peer.port", "net.sock.host.port"}
_HOSTPORT = re.compile(r"(127\.0\.0\.1|localhost):\d{2,5}")


class Normaliser:
    """First-seen-order id mapping per kind (trace/span), timestamps dropped, stacktraces reduced."""

    def __init__(self) -> None:
        self.maps = {"T": {}, "S": {}}

    def _id(self, kind: str, value: str) -> str:
        m = self.maps[kind]
        return f"{kind}{m.setdefault(value, len(m) + 1)}"

    def _attrs(self, attrs: list[dict]) -> list[dict]:
        out = []
        for kv in attrs:
            kv = dict(kv)
            if kv.get("key") in PORT_KEYS:
                kv["value"] = {"int_value": "<port>"}
            elif "string_value" in kv.get("value", {}):
                kv["value"] = {"string_value": _HOSTPORT.sub(r"\1:<port>", kv["value"]["string_value"])}
            if kv.get("key") == "exception.stacktrace":
                v = any_value(kv.get("value", {}))
                lines = [l for l in str(v).splitlines() if l.strip()]
                kv["value"] = {"string_value": {"first": lines[0] if lines else "", "last": lines[-1] if lines else "", "nlines>1": len(lines) > 1}}
            out.append(kv)
        return out

    def walk(self, node):
        if isinstance(node, dict):
            out = {}
            for k, v in node.items():
                if k in TIME_KEYS:
                    out[k] = "<time>"
                elif k in ID_KEYS and isinstance(v, str):
                    out[k] = self._id(ID_KEYS[k], v)
                elif k == "attributes" and isinstance(v, list):
                    out[k] = [self.walk(x) for x in self._attrs(v)]
                else:
                    out[k] = self.walk(v)
            return out
        if isinstance(node, list):
            return [self.walk(x) for x in node]
        return node

    def request(self, decoded: dict) -> dict:
        d = self.walk(decoded)
        for rs in d.get("resource_spans", []):
            res = rs.get("resource")
            if res and "attributes" in res:
                res["attributes"] = [a for a in res["attributes"] if a.get("key") not in RANDOM_RESOURCE_KEYS]
        return d


def normalise_run(run: Run) -> dict:
    """Every span of the run as one flat list ordered by end time (ties: export order), ids mapped to first-seen order.

    Stock and rustotel may cut batches at different moments and ResourceSpans/ScopeSpans group by scope inside a
    request, so the cross-request order is not comparable; the end-time order is (scenarios end spans in a fixed
    order). Resources/scopes are listed once and referenced by index. Byte-exact ordering inside one request is
    covered by the strict tests.
    """
    n = Normaliser()
    flat = []
    for d in run.decoded:
        for rs in d.get("resource_spans", []):
            for ss in rs.get("scope_spans", []):
                for sp in ss.get("spans", []):
                    flat.append((int(sp.get("end_time_unix_nano", 0)), len(flat), rs, ss, sp))
    flat.sort(key=lambda t: (t[0], t[1]))
    resources: list = []
    spans = []
    for _, _, rs, ss, sp in flat:
        res = n.request({"resource_spans": [{"resource": rs.get("resource")}]})["resource_spans"][0].get("resource")
        key = json.dumps([res, rs.get("schema_url")], sort_keys=True)
        keys = [json.dumps([r["resource"], r["schema_url"]], sort_keys=True) for r in resources]
        if key not in keys:
            resources.append({"resource": res, "schema_url": rs.get("schema_url")})
            keys.append(key)
        spans.append(
            {
                "resource": keys.index(key),
                "scope": ss.get("scope"),
                "scope_schema_url": ss.get("schema_url"),
                "span": n.walk(sp),
            }
        )
    return {"resources": resources, "spans": spans}


def norm_logs(logs: list[dict]) -> list[tuple]:
    return sorted((l["logger"], l["level"], _ADDR.sub("0xADDR", l["message"])) for l in logs)


def span_times_ok(run: Run) -> list[str]:
    """Sanity of the raw timestamps (they are dropped by the normaliser)."""
    bad = []
    for _, _, sp in run.spans():
        s, e = int(sp.get("start_time_unix_nano", 0)), int(sp.get("end_time_unix_nano", 0))
        if not s or not e:
            bad.append(f"{sp.get('name')}: missing time")
    return bad


_RUST_ERR: list[str | None] = []


def require_rust() -> None:
    """pytest.skip unless `import rustotel` works (cached)."""
    import pytest

    if not _RUST_ERR:
        _RUST_ERR.append(rustotel_importable())
    if _RUST_ERR[0]:
        pytest.skip(f"import rustotel failed: {_RUST_ERR[0]}")


def dumps(x) -> str:
    return json.dumps(x, indent=1, sort_keys=False, default=repr)


def assert_same(a, b, what: str) -> None:
    import difflib

    import pytest

    if dumps(a) != dumps(b):  # json text: NaN == NaN here
        diff = "\n".join(difflib.unified_diff(dumps(a).splitlines(), dumps(b).splitlines(), "stock", "rustotel", lineterm="", n=4))
        pytest.fail(f"{what} differs (stock -> rustotel):\n{diff[:6000]}")
