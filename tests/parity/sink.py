# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""In-process OTLP/HTTP trace sink for the parity tests and the benchmarks.

It keeps every raw request body and its headers
(so byte-level comparisons are possible) and decodes them lazily into a normalised nested dict
that mirrors the wire semantics (``ListFields``: proto3 scalar defaults omitted, set
sub-messages and set oneof members kept even when empty).

Usage::

    with Sink() as sink:
        ... point an exporter at ``sink.traces_endpoint`` ...
        reqs = sink.wait_for_spans(3)
        decoded = [decode_request(r.body) for r in reqs]

Run as a script it serves forever (``python sink.py [port]``) and answers ``GET /stats`` with
counters; used by ``bench/`` where the sink lives in its own process on its own core.
"""
from __future__ import annotations

import gzip
import json
import sys
import threading
import time
import zlib
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from google.protobuf.message import Message
from opentelemetry.proto.collector.trace.v1 import trace_service_pb2 as ts


@dataclass
class Captured:
    path: str
    headers: dict[str, str]
    wire_body: bytes  # as sent (possibly compressed)
    body: bytes  # decompressed protobuf payload
    received_ns: int = field(default_factory=time.monotonic_ns)

    def request(self) -> ts.ExportTraceServiceRequest:
        req = ts.ExportTraceServiceRequest()
        req.ParseFromString(self.body)
        return req

    def span_count(self) -> int:
        return sum(len(ss.spans) for rs in self.request().resource_spans for ss in rs.scope_spans)


def _decompress(raw: bytes, encoding: str | None) -> bytes:
    if encoding == "gzip":
        return gzip.decompress(raw)
    if encoding == "deflate":
        return zlib.decompress(raw)
    return raw


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server: "_Server"

    def do_POST(self) -> None:
        n = int(self.headers.get("content-length") or 0)
        raw = self.rfile.read(n)
        if self.headers.get("transfer-encoding", "").lower() == "chunked":
            raw = self._read_chunked(raw)
        headers = {k.lower(): v for k, v in self.headers.items()}
        try:
            body = _decompress(raw, headers.get("content-encoding"))
        except Exception:  # noqa: BLE001 - recorded as-is so the test can complain
            body = raw
        cap = Captured(self.path, headers, raw, body)
        with self.server.lock:
            if self.server.keep:
                self.server.captured.append(cap)
            self.server.n += 1
            self.server.bytes += len(body)
            if self.server.count_spans:
                try:
                    self.server.spans += cap.span_count()
                except Exception:  # noqa: BLE001
                    self.server.bad += 1
        with self.server.lock:
            status = self.server.statuses.pop(0) if self.server.statuses else self.server.status
        headers: dict[str, str] = {}
        if isinstance(status, tuple):
            status, headers = status
        if status == 0:  # the connection is dropped without an answer
            self.close_connection = True
            return
        out = ts.ExportTraceServiceResponse().SerializeToString()
        self.send_response(status)
        for name, value in headers.items():
            self.send_header(name, value)
        self.send_header("Content-Type", "application/x-protobuf")
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)

    def _read_chunked(self, first: bytes) -> bytes:
        # BaseHTTPRequestHandler does not de-chunk; only used when an exporter streams.
        out = bytearray()
        data = first
        while True:
            line, _, data = data.partition(b"\r\n")
            size = int(line.split(b";")[0] or b"0", 16)
            if size == 0:
                return bytes(out)
            out += data[:size]
            data = data[size + 2 :]

    def do_GET(self) -> None:
        if self.path.startswith("/stats"):
            with self.server.lock:
                out = json.dumps(
                    dict(requests=self.server.n, spans=self.server.spans, bytes=self.server.bytes, bad=self.server.bad)
                ).encode()
            if self.path.startswith("/stats?reset"):
                self.server.reset()
        else:
            out = b"{}"
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)

    def log_message(self, *a: object) -> None:
        pass


class _Server(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, addr: tuple[str, int], *, count_spans: bool, keep: bool) -> None:
        super().__init__(addr, _Handler)
        self.lock = threading.Lock()
        self.count_spans = count_spans
        self.keep = keep
        self.status = 200
        # one-shot answers consumed by consecutive requests: a status code, (code, headers), or 0 to drop the connection
        self.statuses: list[int | tuple[int, dict[str, str]]] = []
        self.reset()

    def reset(self) -> None:
        self.captured: list[Captured] = []
        self.n = 0
        self.spans = 0
        self.bytes = 0
        self.bad = 0


class Sink:
    """Start/stop an OTLP/HTTP sink on 127.0.0.1 (port 0 = ephemeral)."""

    def __init__(self, port: int = 0, *, count_spans: bool = True) -> None:
        self._server = _Server(("127.0.0.1", port), count_spans=count_spans, keep=True)
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True, name="otlp-sink")

    @property
    def port(self) -> int:
        return self._server.server_address[1]

    @property
    def endpoint(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    @property
    def traces_endpoint(self) -> str:
        return f"{self.endpoint}/v1/traces"

    def start(self) -> "Sink":
        self._thread.start()
        return self

    def stop(self) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(5)

    def __enter__(self) -> "Sink":
        return self.start()

    def __exit__(self, *exc: object) -> None:
        self.stop()

    def set_status(self, code: int) -> None:
        self._server.status = code

    def queue_statuses(self, *codes: "int | tuple[int, dict[str, str]]") -> None:
        """The next len(codes) requests are answered with these status codes, ``(code, headers)``
        or, for 0, no answer at all (the connection is closed); then back to 200."""
        self._server.statuses.extend(codes)

    @property
    def requests(self) -> list[Captured]:
        with self._server.lock:
            return list(self._server.captured)

    @property
    def span_count(self) -> int:
        return self._server.spans

    def reset(self) -> None:
        with self._server.lock:
            self._server.reset()

    def wait_for_spans(self, n: int, timeout: float = 10.0) -> list[Captured]:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.span_count >= n:
                break
            time.sleep(0.01)
        return self.requests


# --------------------------------------------------------------------------- decoding

_ID_FIELDS = {"trace_id", "span_id", "parent_span_id"}
_ENUM_NAMES = {
    ("Span", "kind"): {0: "UNSPECIFIED", 1: "INTERNAL", 2: "SERVER", 3: "CLIENT", 4: "PRODUCER", 5: "CONSUMER"},
    ("Status", "code"): {0: "UNSET", 1: "OK", 2: "ERROR"},
}


def message_to_dict(msg: Message) -> dict:
    """Wire-faithful nested dict: only fields that would be on the wire (``ListFields``)."""
    out: dict = {}
    for fd, value in msg.ListFields():
        name = fd.name
        if fd.is_repeated:
            if fd.message_type is not None and fd.message_type.GetOptions().map_entry:
                value = {k: v for k, v in value.items()}
            elif fd.message_type is not None:
                value = [message_to_dict(v) for v in value]
            else:
                value = list(value)
        elif fd.message_type is not None:
            value = message_to_dict(value)
        elif isinstance(value, bytes):
            value = value.hex()
        enum = _ENUM_NAMES.get((msg.DESCRIPTOR.name, name))
        if enum is not None:
            value = enum.get(value, value)
        out[name] = value
    return out


def decode_request(body: bytes) -> dict:
    req = ts.ExportTraceServiceRequest()
    req.ParseFromString(body)
    return message_to_dict(req)


def any_value(d: dict) -> object:
    """Plain python value of a decoded AnyValue dict (``None`` for an empty AnyValue)."""
    if not d:
        return None
    (k, v), = d.items()
    if k == "array_value":
        return [any_value(x) for x in v.get("values", [])]
    if k == "kvlist_value":
        return {kv["key"]: any_value(kv.get("value", {})) for kv in v.get("values", [])}
    return v


def iter_spans(decoded: dict):
    for rs in decoded.get("resource_spans", []):
        for ss in rs.get("scope_spans", []):
            yield rs, ss, ss.get("spans", [])


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 and sys.argv[1].isdigit() else 0
    srv = _Server(("127.0.0.1", port), count_spans="--nocount" not in sys.argv, keep=False)
    print(f"sink listening on {srv.server_address[1]}", flush=True)
    srv.serve_forever()
