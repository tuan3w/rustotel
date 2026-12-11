# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""FastAPI under uvicorn with the REAL fastapi/asgi instrumentation (+ every other instrumentation the
venv ships when activated by `opentelemetry-instrument`), once per SDK; the exported spans must match."""
from __future__ import annotations

import http.client
import json
import os
import signal
import socket
import subprocess
import time
from pathlib import Path

import harness
import pytest
from harness import HERE, REPO, VENV_PY, assert_same
from sink import Sink

VENV_BIN = Path(VENV_PY).parent
TP = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-{}"

REQUESTS = [
    ("GET", "/items/42?q=hello%20world&limit=5", {}, None),
    ("GET", "/ping", {}, None),
    ("GET", "/nothing", {}, None),
    ("GET", "/boom", {}, None),
    ("GET", "/sync/abc", {}, None),
    ("GET", "/http-error", {}, None),
    ("GET", "/items/notint", {}, None),
    ("POST", "/echo", {"traceparent": TP.format("01"), "tracestate": "congo=t61rcWkgMzE,rojo=00f067aa0ba902b7", "baggage": "user=alice,tenant=t1", "content-type": "application/json"}, b'{"a":1}'),
    ("GET", "/ping", {"traceparent": TP.format("00")}, None),
    ("GET", "/n/3", {"traceparent": TP.format("03")}, None),
]


def listen_socket() -> socket.socket:
    """Pre-bound listening socket handed to uvicorn by fd: no free-port race with other agents."""
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    s.listen(128)
    s.set_inheritable(True)
    return s


def server_env(mode: str, side: str, endpoint: str, fd: int) -> dict[str, str]:
    env = harness.base_env(
        {
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT": endpoint,
            "OTEL_TRACES_EXPORTER": "otlp",
            "OTEL_EXPORTER_OTLP_PROTOCOL": "http/protobuf",
            "OTEL_METRICS_EXPORTER": "none",
            "OTEL_LOGS_EXPORTER": "none",
            "OTEL_SERVICE_NAME": "parity-fastapi",
            "OTEL_RESOURCE_ATTRIBUTES": "deployment.environment=parity",
            "OTEL_BSP_SCHEDULE_DELAY": "200",
            "PARITY_FD": str(fd),
            "PARITY_MODE": mode,
            "PARITY_SIDE": side,
            "PATH": f"{VENV_BIN}:{os.environ.get('PATH', '')}",
        },
        side,
    )
    if mode == "auto" and side == "rustotel":
        env.update(OTEL_PYTHON_CONFIGURATOR="rustotel", OTEL_PYTHON_TRACER_PROVIDER="rustotel")
    return env


_CACHE: dict = {}


def run_server(mode: str, side: str) -> dict:
    key = (mode, side)
    if key in _CACHE:
        return _CACHE[key]
    if side == "rustotel":
        harness.require_rust()
    lsock = listen_socket()
    port = lsock.getsockname()[1]
    with Sink() as sink:
        env = server_env(mode, side, sink.traces_endpoint, lsock.fileno())
        if mode == "auto":
            cmd = [str(VENV_BIN / "opentelemetry-instrument"), VENV_PY, str(HERE / "fastapi_server.py")]
        else:
            cmd = [VENV_PY, str(HERE / "fastapi_server.py")]
        proc = subprocess.Popen(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, pass_fds=[lsock.fileno()])
        try:
            responses = []
            for method, path, headers, body in REQUESTS:
                # the first request waits in the listen backlog until the server has started
                c = http.client.HTTPConnection("127.0.0.1", port, timeout=90)
                c.request(method, path, body=body, headers={"user-agent": "parity-client/1", "accept": "*/*", **headers})
                resp = c.getresponse()
                responses.append((method, path, resp.status, resp.read().decode()))
                c.close()
            time.sleep(0.5)
            proc.send_signal(signal.SIGINT)
            try:
                out, _ = proc.communicate(timeout=30)
            except subprocess.TimeoutExpired:
                proc.kill()
                out, _ = proc.communicate()
        finally:
            if proc.poll() is None:
                proc.kill()
            lsock.close()
        run = harness.Run(side, f"fastapi-{mode}", {"obs": responses, "logs": [], "server_output": out}, sink.requests)
        _CACHE[key] = {"run": run, "responses": responses, "output": out}
        return _CACHE[key]


MODES = ["auto", "explicit"]


@pytest.mark.parametrize("mode", MODES)
def test_server_runs_and_exports(mode):
    for side in ("stock", "rustotel"):
        r = run_server(mode, side)
        want = "rustotel" if side == "rustotel" else "opentelemetry"
        assert f"PROVIDER {want}\n" in r["output"], (side, mode, r["output"][:500])  # activation really picked the intended SDK
        names = [sp["name"] for _, _, sp in r["run"].spans()]
        assert any(n.startswith("GET /items/{item_id}") for n in names), (side, names, r["output"][-2000:])
        assert [x[2] for x in r["responses"]] == [200, 200, 404, 500, 200, 418, 422, 200, 200, 200], r["responses"]
        import re

        errors = set(re.findall(r"^[\w.]+(?:Error|Exception|Warning): .*$", r["output"], re.M))
        assert errors <= {"RuntimeError: kaboom"}, (side, errors, r["output"][-3000:])  # the route's own exception only


@pytest.mark.parametrize("mode", MODES)
def test_fastapi_responses_equal(mode):
    assert_same(run_server(mode, "stock")["responses"], run_server(mode, "rustotel")["responses"], "HTTP responses")


@pytest.mark.parametrize("mode", MODES)
def test_fastapi_all_spans_equal(mode):
    """Every exported span (server, http send/receive internal, children), resource, scope: equal after normalisation."""
    s, r = run_server(mode, "stock")["run"], run_server(mode, "rustotel")["run"]
    assert_same(harness.normalise_run(s), harness.normalise_run(r), "normalised OTLP spans")


def _server_spans(run: harness.Run):
    norm = harness.normalise_run(run)
    return [
        {"resource": norm["resources"][x["resource"]], "scope": x["scope"], "span": x["span"]}
        for x in norm["spans"]
        if x["span"]["kind"] == "SERVER"
    ]


@pytest.mark.parametrize("mode", MODES)
def test_fastapi_server_span_field_by_field(mode):
    """The SERVER spans: name, kind, status, attributes (incl. enduser.id set through the API), scope, resource, flags, events."""
    s, r = _server_spans(run_server(mode, "stock")["run"]), _server_spans(run_server(mode, "rustotel")["run"])
    assert len(s) == len(r) == len(REQUESTS) - 1, (len(s), len(r))  # all but the unsampled-parent request
    assert [x["span"]["name"] for x in s] == [x["span"]["name"] for x in r]
    for a, b in zip(s, r):
        n = a["span"]["name"]
        for field in sorted(set(a["span"]) | set(b["span"])):
            assert a["span"].get(field) == b["span"].get(field), f"{n}: span field {field!r}: stock={a['span'].get(field)!r} rust={b['span'].get(field)!r}"
        assert a["scope"] == b["scope"], n
        assert a["resource"] == b["resource"], n


@pytest.mark.parametrize("mode", MODES)
def test_fastapi_usr_id_and_parent_propagation(mode):
    """Semantic anchors (not only 'equal to stock'): enduser.id on the server span, remote parent honoured, 500 -> ERROR + exception."""
    r = run_server(mode, "rustotel")
    import sink as sk

    by_name = {}
    for d in r["run"].decoded:
        for rs, ss, spans in sk.iter_spans(d):
            for sp in spans:
                by_name.setdefault(sp["name"], []).append(sp)
    item = by_name["GET /items/{item_id}"][0]
    attrs = {a["key"]: sk.any_value(a["value"]) for a in item["attributes"]}
    assert attrs["enduser.id"] == "user-42"
    assert item["kind"] == "SERVER"
    boom = by_name["GET /boom"][0]
    assert boom["status"].get("code") == "ERROR", boom["status"]
    assert any(e["name"] == "exception" for e in boom.get("events", []))
    echo = by_name["POST /echo"][0]
    assert echo["trace_id"] == "0af7651916cd43dd8448eb211c80319c"
    assert echo["parent_span_id"] == "b7ad6b7169203331"
    assert echo["trace_state"] == "congo=t61rcWkgMzE,rojo=00f067aa0ba902b7"
