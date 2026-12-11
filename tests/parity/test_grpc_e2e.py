# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""End to end over OTLP/gRPC: the FastAPI app under `opentelemetry-instrument uvicorn ...` (the entry point binary,
started the way a container image would), once with the stock SDK + stock grpc exporter and once with rustotel,
each exporting to its own in-process grpcio TraceService sink; every span must arrive and the spans must equal the
stock ones after normalisation.

How the server is stopped matters (see VARIANTS): uvicorn handles SIGTERM, shuts down gracefully, then RE-RAISES the
signal with the default handler, so the process dies by SIGTERM (returncode -15) and the atexit hooks of the SDK
(provider shutdown -> final flush) never run: spans still queued in the batch processor are lost, with the stock SDK
and with rustotel alike. SIGINT (KeyboardInterrupt) exits normally and does flush."""
from __future__ import annotations

import http.client
import os
import re
import signal
import subprocess
import tempfile
import time
import threading
from concurrent import futures

import grpc
import harness
import pytest
from harness import HERE, assert_same
from opentelemetry.proto.collector.trace.v1 import trace_service_pb2 as ts
from opentelemetry.proto.collector.trace.v1 import trace_service_pb2_grpc as ts_grpc
from sink import Captured, any_value, iter_spans
from test_fastapi_parity import TP, VENV_BIN, _server_spans, listen_socket

N_REQUESTS = 200
ROUTES = [
    "/items/{i}?q=hello%20world&limit=5",
    "/ping",
    "/nothing",
    "/boom",
    "/sync/abc",
    "/http-error",
    "/items/notint",
    "/n/3",
]
STATUS = {"/items/{i}?q=hello%20world&limit=5": 200, "/ping": 200, "/nothing": 404, "/boom": 500, "/sync/abc": 200, "/http-error": 418, "/items/notint": 422, "/n/3": 200}


def requests_plan() -> list[tuple[str, str, dict, bytes | None]]:
    plan = [("GET", "/provider", {}, None)]
    for i in range(N_REQUESTS - 1):
        route = ROUTES[i % len(ROUTES)]
        plan.append(("GET", route.replace("{i}", str(i)), {"traceparent": TP.format("01")} if i % 5 == 0 else {}, None))
    plan[-1] = ("POST", "/echo", {"baggage": "user=alice", "content-type": "application/json"}, b'{"a":1}')
    return plan


class GrpcSink(ts_grpc.TraceServiceServicer):
    """In-process grpcio OTLP TraceService: records every ExportTraceServiceRequest as a sink.Captured."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.captured: list[Captured] = []
        self.metadata: list[dict[str, str]] = []
        self.server = grpc.server(futures.ThreadPoolExecutor(max_workers=4))
        ts_grpc.add_TraceServiceServicer_to_server(self, self.server)
        self.port = self.server.add_insecure_port("127.0.0.1:0")

    def Export(self, request, context):  # noqa: N802 - grpc method name
        body = request.SerializeToString()
        with self.lock:
            self.captured.append(Captured("/opentelemetry.proto.collector.trace.v1.TraceService/Export", {}, body, body))
            self.metadata.append({k: v for k, v in context.invocation_metadata()})
        return ts.ExportTraceServiceResponse()

    def __enter__(self) -> "GrpcSink":
        self.server.start()
        return self

    def __exit__(self, *exc: object) -> None:
        self.server.stop(0).wait(5)

    @property
    def endpoint(self) -> str:
        return f"http://127.0.0.1:{self.port}"


def server_env(side: str, endpoint: str, delay_ms: int) -> dict[str, str]:
    env = harness.base_env(
        {
            "OTEL_EXPORTER_OTLP_ENDPOINT": endpoint,
            "OTEL_TRACES_EXPORTER": "otlp",
            "OTEL_EXPORTER_OTLP_PROTOCOL": "grpc",
            "OTEL_METRICS_EXPORTER": "none",
            "OTEL_LOGS_EXPORTER": "none",
            "OTEL_SERVICE_NAME": "parity-fastapi",
            "OTEL_BSP_SCHEDULE_DELAY": str(delay_ms),
            "OTEL_RESOURCE_ATTRIBUTES": "deployment.environment=parity",
            "PATH": f"{VENV_BIN}:{os.environ.get('PATH', '')}",
        },
        side,
    )
    if side == "rustotel":
        env.update(OTEL_PYTHON_CONFIGURATOR="rustotel", OTEL_PYTHON_TRACER_PROVIDER="rustotel")
    return env


# name -> (signal, OTEL_BSP_SCHEDULE_DELAY ms, seconds to wait before the signal)
VARIANTS = {
    "sigint": (signal.SIGINT, 60000, 0.0),  # only the exit-time flush exports the tail: deterministic drain
    "sigterm": (signal.SIGTERM, 200, 1.0),  # what an orchestrator sends: the schedule delay did the exporting before the kill
    "sigterm-noflush": (signal.SIGTERM, 60000, 0.0),  # SIGTERM right after the last request: the queued tail is lost (both SDKs)
}
_CACHE: dict[tuple[str, str, str], dict] = {}
FLUSHED = ["sigint", "sigterm"]


def run_side(side: str, variant: str = "sigint", app: str = "fastapi_app:app") -> dict:
    sig, delay_ms, pause = VARIANTS[variant]
    key = (side, variant, app)
    if key in _CACHE:
        return _CACHE[key]
    if side == "rustotel":
        harness.require_rust()
    lsock = listen_socket()
    port = lsock.getsockname()[1]
    with GrpcSink() as sink:
        # production CMD: opentelemetry-instrument uvicorn <app> ... --no-server-header (the pre-bound socket replaces --host/--port)
        cmd = [
            str(VENV_BIN / "opentelemetry-instrument"), str(VENV_BIN / "uvicorn"), app,
            "--fd", str(lsock.fileno()), "--ws-ping-interval", "10", "--ws-ping-timeout", "10", "--no-server-header",
        ]  # fmt: skip
        log = tempfile.TemporaryFile("w+", dir="/tmp")  # a pipe would fill up: 25 tracebacks > 64 KiB
        proc = subprocess.Popen(cmd, cwd=HERE, env=server_env(side, sink.endpoint, delay_ms), stdout=log, stderr=subprocess.STDOUT, text=True, pass_fds=[lsock.fileno()])
        try:
            responses = []
            for method, path, headers, body in requests_plan():
                c = http.client.HTTPConnection("127.0.0.1", port, timeout=90)  # the first one waits in the backlog until startup is done
                c.request(method, path, body=body, headers={"user-agent": "parity-client/1", "accept": "*/*", **headers})
                resp = c.getresponse()
                responses.append((method, path, resp.status, resp.read().decode()))
                c.close()
            time.sleep(pause)
            proc.send_signal(sig)
            try:
                proc.wait(timeout=60)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        finally:
            if proc.poll() is None:
                proc.kill()
            lsock.close()
        log.seek(0)
        out = log.read()
        log.close()
        run = harness.Run(side, "fastapi-grpc-e2e", {"obs": responses, "logs": [], "server_output": out}, sink.captured)
        _CACHE[key] = {"run": run, "responses": responses, "output": out, "returncode": proc.returncode, "metadata": sink.metadata}
        return _CACHE[key]


def _all_spans(run: harness.Run) -> list[dict]:
    return [sp for d in run.decoded for _, ss, spans in iter_spans(d) for sp in spans]


SIDES = ["stock", "rustotel"]


@pytest.mark.parametrize("variant", FLUSHED)
@pytest.mark.parametrize("side", SIDES)
def test_every_request_answered_and_server_shut_down_cleanly(side, variant):
    r = run_side(side, variant)
    plan = requests_plan()
    assert [x[:2] for x in r["responses"]] == [(m, p) for m, p, _, _ in plan]
    want = [200] + [STATUS[ROUTES[i % len(ROUTES)]] for i in range(N_REQUESTS - 2)] + [200]
    assert [x[2] for x in r["responses"]] == want
    assert r["returncode"] in (0, 130, -VARIANTS[variant][0]), (r["returncode"], r["output"][-3000:])
    assert "Finished server process" in r["output"], r["output"][-3000:]  # uvicorn shut down gracefully before exiting
    errors = set(re.findall(r"^[\w.]+(?:Error|Exception|Warning): .*$", r["output"], re.M))
    assert errors <= {"RuntimeError: kaboom", "KeyboardInterrupt"}, (errors, r["output"][-3000:])  # the route's own exception only
    assert "falling back" not in r["output"], r["output"][-3000:]


@pytest.mark.parametrize("variant", FLUSHED)
def test_rustotel_run_really_used_the_native_provider(variant):
    s, r = run_side("stock", variant), run_side("rustotel", variant)
    assert r["responses"][0][3] == '{"module":"rustotel"}', r["responses"][0]  # type(get_tracer_provider()) inside the server
    assert s["responses"][0][3] == '{"module":"opentelemetry"}', s["responses"][0]
    assert "falling back" not in r["output"], r["output"][-3000:]
    assert "falling back" not in s["output"]


@pytest.mark.parametrize("variant", FLUSHED)
@pytest.mark.parametrize("side", SIDES)
def test_all_spans_arrive_over_grpc(side, variant):
    r = run_side(side, variant)
    spans = _all_spans(r["run"])
    servers = [sp for sp in spans if sp["kind"] == "SERVER"]
    assert len(servers) == N_REQUESTS, (side, len(servers))  # one SERVER span per request, none lost or duplicated
    assert len({sp["span_id"] for sp in spans}) == len(spans), "duplicate span ids"
    assert len(r["run"].requests) > 1, "more spans than one export batch: the schedule and the final flush both exported"
    assert all("content-type" not in m or m["content-type"].startswith("application/grpc") for m in r["metadata"])


@pytest.mark.parametrize("variant", FLUSHED)
def test_span_count_equals_stock(variant):
    s, r = run_side("stock", variant), run_side("rustotel", variant)
    ns, nr = len(_all_spans(s["run"])), len(_all_spans(r["run"]))
    assert ns == nr, f"stock exported {ns} spans, rustotel {nr}"
    assert ns > N_REQUESTS


@pytest.mark.parametrize("variant", FLUSHED)
def test_all_spans_equal_stock(variant):
    """Every span (server, asgi send/receive internal, children), resource, scope: parents, names, kinds, status, attributes."""
    s, r = run_side("stock", variant)["run"], run_side("rustotel", variant)["run"]
    assert_same(harness.normalise_run(s), harness.normalise_run(r), "normalised OTLP/gRPC spans")


@pytest.mark.parametrize("variant", FLUSHED)
def test_server_spans_field_by_field(variant):
    s, r = _server_spans(run_side("stock", variant)["run"]), _server_spans(run_side("rustotel", variant)["run"])
    assert len(s) == len(r) == N_REQUESTS
    for i, (a, b) in enumerate(zip(s, r)):
        n = a["span"]["name"]
        for field in sorted(set(a["span"]) | set(b["span"])):
            assert a["span"].get(field) == b["span"].get(field), f"#{i} {n}: span field {field!r}: stock={a['span'].get(field)!r} rust={b['span'].get(field)!r}"
        assert a["scope"] == b["scope"], n
        assert a["resource"] == b["resource"], n


def test_semantics_anchors():
    """Not only 'equal to stock': enduser.id on the server span, remote parent honoured, 500 -> ERROR + exception event."""
    spans = _all_spans(run_side("rustotel")["run"])
    items = [sp for sp in spans if sp["name"] == "GET /items/{item_id}"]
    assert items and {a["key"]: any_value(a["value"]) for a in items[0]["attributes"]}["enduser.id"] == "user-42"
    boom = [sp for sp in spans if sp["name"] == "GET /boom"]
    assert boom and all(b["status"].get("code") == "ERROR" and any(e["name"] == "exception" for e in b["events"]) for b in boom)
    remote = [sp for sp in spans if sp["kind"] == "SERVER" and sp.get("parent_span_id")]
    assert remote and all(sp["trace_id"] == "0af7651916cd43dd8448eb211c80319c" and sp["parent_span_id"] == "b7ad6b7169203331" for sp in remote)


def test_sigterm_without_flush_behaves_like_stock():
    """uvicorn re-raises SIGTERM: the process dies without the atexit flush, so the queued tail is lost. rustotel must
    not do better or worse than the stock SDK here (a divergence would mean a different shutdown path)."""
    s, r = run_side("stock", "sigterm-noflush"), run_side("rustotel", "sigterm-noflush")
    assert s["returncode"] == r["returncode"] == -signal.SIGTERM, (s["returncode"], r["returncode"])
    ns, nr = len(_all_spans(s["run"])), len(_all_spans(r["run"]))
    assert ns == nr, f"stock exported {ns} spans before the kill, rustotel {nr}"
