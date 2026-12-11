# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""A local OTLP/HTTP sink for the exporter conformance tests.

Replaces the ``requests.Session`` mocks of the upstream exporter tests: the
native exporter talks real HTTP to this server, and the tests inspect what was
received (path, headers, decoded ``ExportTraceServiceRequest``).
"""

from __future__ import annotations

import gzip
import socket
import threading
import time
import zlib
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import (
    ExportTraceServiceRequest,
)


@dataclass
class Received:
    method: str
    path: str
    headers: dict[str, str]  # lower-cased names
    raw_body: bytes
    at: float = field(default_factory=time.monotonic)

    @property
    def body(self) -> bytes:
        enc = self.headers.get("content-encoding", "").lower()
        if enc == "gzip":
            return gzip.decompress(self.raw_body)
        if enc == "deflate":
            return zlib.decompress(self.raw_body)
        return self.raw_body

    def decode(self) -> ExportTraceServiceRequest:
        return ExportTraceServiceRequest.FromString(self.body)


class OtlpSink:
    """Threaded HTTP server; ``statuses`` is consumed one per request (the last repeats). An entry
    is a status code, ``(code, headers)``, or 0 to close the connection without an answer."""

    def __init__(self, statuses=(200,), delay: float = 0.0, port: int = 0, reason: str | None = None):
        self.requests: list[Received] = []
        self.statuses = list(statuses)
        self.delay = delay
        self.reason = reason
        self._lock = threading.Lock()
        sink = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):  # silence
                pass

            def do_POST(self):  # noqa: N802
                length = int(self.headers.get("Content-Length", "0"))
                if self.headers.get("Transfer-Encoding", "").lower() == "chunked":
                    body = b""
                    while True:
                        size = int(self.rfile.readline().strip() or b"0", 16)
                        if size == 0:
                            self.rfile.readline()
                            break
                        body += self.rfile.read(size)
                        self.rfile.readline()
                else:
                    body = self.rfile.read(length)
                with sink._lock:
                    sink.requests.append(
                        Received(
                            "POST",
                            self.path,
                            {k.lower(): v for k, v in self.headers.items()},
                            body,
                        )
                    )
                    idx = len(sink.requests) - 1
                    status = sink.statuses[min(idx, len(sink.statuses) - 1)]
                headers = {}
                if isinstance(status, tuple):
                    status, headers = status
                if status == 0:
                    self.close_connection = True
                    return
                if sink.delay:
                    time.sleep(sink.delay)
                try:
                    self.send_response(status, sink.reason)
                    for name, value in headers.items():
                        self.send_header(name, value)
                    self.send_header("Content-Type", "application/x-protobuf")
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                except (BrokenPipeError, ConnectionResetError):
                    pass

        self._server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
        self._server.daemon_threads = True
        self.port = self._server.server_address[1]
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    @property
    def traces_url(self) -> str:
        return self.url + "/v1/traces"

    def __enter__(self) -> "OtlpSink":
        self._thread.start()
        return self

    def __exit__(self, *exc) -> None:
        self._server.shutdown()
        self._server.server_close()

    def wait_for(self, count: int, timeout: float = 5.0) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if len(self.requests) >= count:
                return True
            time.sleep(0.01)
        return len(self.requests) >= count


def closed_port() -> int:
    """A localhost port nobody listens on (connection refused)."""
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]
