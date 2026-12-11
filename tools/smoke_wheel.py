#!/usr/bin/env python3
"""Smoke test of an INSTALLED rustotel wheel, in a venv that holds only tools/ci/smoke.txt + the wheel.

    python tools/smoke_wheel.py --version 0.1.0

Run it from a directory that is not the source tree (the release job uses a temp dir), so the
package under test is the one in site-packages. It checks, in order:

1. the package, the native module and the distribution metadata (version, entry points);
2. a span through `rustotel.TracerProvider` into a stock in-memory exporter;
3. `opentelemetry-instrument` with OTEL_PYTHON_CONFIGURATOR=rustotel exporting over OTLP/gRPC to a
   local grpcio sink, and over OTLP/HTTP to a local stdlib sink: the sink must receive the span,
   its attributes and the resource, after a normal interpreter exit (the atexit flush);
4. the native ASGI middleware around a bare ASGI app (`pip install rustotel[asgi]` dependencies).
"""

from __future__ import annotations

import argparse
import asyncio
import http.server
import importlib.metadata as md
import os
import subprocess
import sys
import tempfile
import threading
import time
from concurrent import futures
from pathlib import Path

HELLO = """
import rustotel
from opentelemetry import trace

provider = trace.get_tracer_provider()
assert type(provider).__module__.startswith("rustotel"), type(provider)
with trace.get_tracer("smoke").start_as_current_span("smoke-span", attributes={"smoke.key": "smoke-value"}):
    pass
provider.force_flush()
print("provider", type(provider).__module__, type(provider).__name__)
print("native exported", provider.stats()["exported"])
"""


def check(condition: bool, message: str) -> None:
    if not condition:
        print(f"FAIL  {message}")
        sys.exit(1)
    print(f"ok    {message}")


def attributes(span) -> dict[str, str]:
    return {kv.key: kv.value.string_value for kv in span.attributes}


def received_span(request) -> tuple[str, dict[str, str], dict[str, str]]:
    resource = request.resource_spans[0]
    span = resource.scope_spans[0].spans[0]
    resource_attributes = {kv.key: kv.value.string_value for kv in resource.resource.attributes}
    return span.name, attributes(span), resource_attributes


def run_hello(env_extra: dict[str, str]) -> subprocess.CompletedProcess[str]:
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("OTEL_", "RUSTOTEL_", "PYTHONPATH"))
    }
    env.update(
        OTEL_PYTHON_CONFIGURATOR="rustotel",
        OTEL_TRACES_EXPORTER="otlp",
        OTEL_METRICS_EXPORTER="none",
        OTEL_LOGS_EXPORTER="none",
        OTEL_SERVICE_NAME="rustotel-smoke",
        OTEL_BSP_SCHEDULE_DELAY="200",
        **env_extra,
    )
    command = [str(Path(sys.executable).parent / "opentelemetry-instrument"), sys.executable, "-c", HELLO]
    result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=60, check=False)
    print(result.stdout.strip())
    if result.returncode != 0 or "provider rustotel" not in result.stdout:
        print(result.stderr)
    check(result.returncode == 0, "opentelemetry-instrument hello exits 0")
    check("provider rustotel" in result.stdout, "the global provider is the rustotel one")
    check("native exported 1" in result.stdout, "the native exporter exported the span (not the stock one)")
    return result


def check_installation(version: str) -> None:
    import rustotel
    from rustotel import _native

    check(rustotel.__version__ == version, f"rustotel.__version__ == {version}")
    check(md.version("rustotel") == version, f"distribution metadata version == {version}")
    check("site-packages" in rustotel.__file__, f"imported from site-packages ({rustotel.__file__})")
    check(_native.__file__.endswith((".so", ".pyd")), f"native module is {Path(_native.__file__).name}")
    check(Path(rustotel.__file__).with_name("py.typed").is_file(), "py.typed is installed")
    check(Path(rustotel.__file__).with_name("_native.pyi").is_file(), "_native.pyi is installed")

    for group, target in (
        ("opentelemetry_tracer_provider", "rustotel._install:tracer_provider_factory"),
        ("opentelemetry_configurator", "rustotel.configurator:RustotelConfigurator"),
    ):
        matches = [ep for ep in md.entry_points(group=group) if ep.name == "rustotel"]
        check(len(matches) == 1 and matches[0].value == target, f"entry point {group}: rustotel = {target}")
        check(callable(matches[0].load()), f"entry point {group} loads")

    names = {f.name for f in md.distribution("rustotel").files or []}
    check({"LICENSE", "NOTICE", "THIRD-PARTY-NOTICES"} <= names, "LICENSE, NOTICE, THIRD-PARTY-NOTICES installed")


def check_sdk_in_memory() -> None:
    import rustotel
    from opentelemetry.sdk.trace.export import SimpleSpanProcessor
    from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

    exporter = InMemorySpanExporter()
    provider = rustotel.TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(exporter))
    with provider.get_tracer("smoke").start_as_current_span("direct") as span:
        span.set_attribute("k", "v")
    provider.shutdown()
    finished = exporter.get_finished_spans()
    check(len(finished) == 1 and finished[0].name == "direct", "TracerProvider -> stock in-memory exporter")
    check(dict(finished[0].attributes) == {"k": "v"}, "span attributes arrive")


def grpc_sink():
    import grpc
    from opentelemetry.proto.collector.trace.v1 import trace_service_pb2, trace_service_pb2_grpc

    requests: list = []

    class Servicer(trace_service_pb2_grpc.TraceServiceServicer):
        def Export(self, request, context):  # noqa: N802 (gRPC method name)
            requests.append(request)
            return trace_service_pb2.ExportTraceServiceResponse()

    server = grpc.server(futures.ThreadPoolExecutor(max_workers=2))
    trace_service_pb2_grpc.add_TraceServiceServicer_to_server(Servicer(), server)
    port = server.add_insecure_port("127.0.0.1:0")
    server.start()
    return server, port, requests


def http_sink():
    requests: list[bytes] = []

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):  # noqa: N802
            body = self.rfile.read(int(self.headers["Content-Length"]))
            requests.append(body)
            self.send_response(200)
            self.send_header("Content-Type", "application/x-protobuf")
            self.send_header("Content-Length", "0")
            self.end_headers()

        def log_message(self, *args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, server.server_address[1], requests


def check_auto_instrumentation_grpc() -> None:
    server, port, requests = grpc_sink()
    try:
        run_hello(
            {
                "OTEL_EXPORTER_OTLP_PROTOCOL": "grpc",
                "OTEL_EXPORTER_OTLP_ENDPOINT": f"http://127.0.0.1:{port}",
            }
        )
    finally:
        server.stop(0)
    check(len(requests) >= 1, "the gRPC sink received an export request")
    name, span_attributes, resource = received_span(requests[0])
    check(name == "smoke-span", "gRPC: span name")
    check(span_attributes.get("smoke.key") == "smoke-value", "gRPC: span attribute")
    check(resource.get("service.name") == "rustotel-smoke", "gRPC: resource service.name")


def check_auto_instrumentation_http() -> None:
    from opentelemetry.proto.collector.trace.v1 import trace_service_pb2

    server, port, requests = http_sink()
    try:
        run_hello(
            {
                "OTEL_EXPORTER_OTLP_PROTOCOL": "http/protobuf",
                "OTEL_EXPORTER_OTLP_ENDPOINT": f"http://127.0.0.1:{port}",
            }
        )
    finally:
        server.shutdown()
    check(len(requests) >= 1, "the HTTP sink received a POST")
    request = trace_service_pb2.ExportTraceServiceRequest()
    request.ParseFromString(requests[0])
    name, span_attributes, resource = received_span(request)
    check(name == "smoke-span", "HTTP: span name")
    check(span_attributes.get("smoke.key") == "smoke-value", "HTTP: span attribute")
    check(resource.get("service.name") == "rustotel-smoke", "HTTP: resource service.name")


def check_asgi() -> None:
    import rustotel
    from opentelemetry.sdk.trace.export import SimpleSpanProcessor
    from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
    from rustotel.instrumentation.asgi import OpenTelemetryMiddleware

    exporter = InMemorySpanExporter()
    provider = rustotel.TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(exporter))

    async def app(scope, receive, send):
        await send({"type": "http.response.start", "status": 200, "headers": []})
        await send({"type": "http.response.body", "body": b"ok"})

    async def call() -> list[dict]:
        sent: list[dict] = []

        async def receive():
            return {"type": "http.request", "body": b"", "more_body": False}

        async def send(message):
            sent.append(message)

        scope = {
            "type": "http",
            "asgi": {"version": "3.0"},
            "http_version": "1.1",
            "method": "GET",
            "scheme": "http",
            "path": "/hello",
            "raw_path": b"/hello",
            "query_string": b"",
            "headers": [(b"host", b"smoke.test")],
            "client": ("127.0.0.1", 50000),
            "server": ("smoke.test", 80),
        }
        await OpenTelemetryMiddleware(app, tracer_provider=provider)(scope, receive, send)
        return sent

    sent = asyncio.run(call())
    provider.force_flush()
    spans = exporter.get_finished_spans()
    server_spans = [s for s in spans if s.kind.name == "SERVER"]
    check([m["type"] for m in sent][:1] == ["http.response.start"], "the app's response passes through")
    check(len(server_spans) == 1 and server_spans[0].name == "GET /hello", "native ASGI middleware: server span 'GET /hello'")
    check(server_spans[0].attributes.get("http.status_code") == 200, "native ASGI middleware: status code 200")
    provider.shutdown()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--version", required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as workdir:
        os.chdir(workdir)
        check_installation(args.version)
        check_sdk_in_memory()
        started = time.monotonic()
        check_auto_instrumentation_grpc()
        check_auto_instrumentation_http()
        check_asgi()
        print(f"smoke: ok ({time.monotonic() - started:.1f}s of end-to-end runs)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
