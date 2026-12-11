# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Runs ONE scenario of the matrix under ONE target in a clean interpreter, in-process.

    RUSTOTEL_ASGI_TARGET=stock|rustotel python -m asgi_parity.driver <scenario> <out.json>

Spans leave through the real OTLP/HTTP exporter of the target SDK (endpoint from the environment,
a sink in the harness); metrics are recorded through the stock SDK with an in-memory reader on both
sides. Requests are driven by calling the ASGI app directly with hand-built scopes (no sockets),
through ``httpx.ASGITransport`` for some, and with a scope-level websocket driver. Trace ids embed
the request ordinal (see ``SeqIds``), which is how the harness matches exported spans to requests.
"""

from __future__ import annotations

import asyncio
import json
import logging
import sys
import traceback
import urllib.parse
from typing import Any

from opentelemetry import metrics, trace
from opentelemetry.sdk.metrics import MeterProvider
from opentelemetry.sdk.metrics.export import InMemoryMetricReader
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace.id_generator import IdGenerator

from . import apps, matrix, target

TIMEOUT_S = 15.0
PARENT_SPAN_ID = "b7ad6b7169203331"
TRACE_ID_LOW = 0xCAFE
SERVICE = "asgi-parity"


def trace_id_for(ordinal: int) -> int:
    """Trace id of request ``ordinal`` (1-based; 0 = outside any request): ordinal on top."""
    return (ordinal << 96) | TRACE_ID_LOW


class SeqIds(IdGenerator):
    """Deterministic ids: root spans of request N get trace ids with N in the top bits, span ids
    count up in creation order. Identical on both sides, so ids and exemplars are comparable."""

    def __init__(self) -> None:
        self.ordinal = 0
        self._trace = 0
        self._span = 0x1000

    def generate_span_id(self) -> int:
        self._span += 1
        return self._span

    def generate_trace_id(self) -> int:
        self._trace += 1
        return trace_id_for(self.ordinal) | (self._trace << 16)


IDS = SeqIds()
HOOK_LOG: list[dict[str, Any]] = []


# --------------------------------------------------------------------------- hooks


def _span_info(span: Any) -> dict[str, Any]:
    kind = getattr(span, "kind", None)
    return {
        "name": getattr(span, "name", None),
        "kind": getattr(kind, "name", kind),
        "recording": span.is_recording(),
    }


def _make_hooks(mode: str) -> dict[str, Any]:
    raising = mode == "raising"

    def server_request_hook(span: Any, scope: dict[str, Any]) -> None:
        HOOK_LOG.append(
            {
                "hook": "server_request",
                "scope": scope["type"],
                "path": scope["path"],
                **_span_info(span),
            }
        )
        span.set_attribute("hook.server.path", scope["path"])
        span.set_attribute("hook.server.type", scope["type"])
        if raising:
            raise RuntimeError("server_request_hook failed")

    def client_request_hook(span: Any, scope: dict[str, Any], message: dict[str, Any]) -> None:
        HOOK_LOG.append(
            {
                "hook": "client_request",
                "scope": scope["type"],
                "message": message["type"],
                **_span_info(span),
            }
        )
        span.set_attribute("hook.receive.type", message["type"])
        if raising:
            raise ValueError("client_request_hook failed")

    def client_response_hook(span: Any, scope: dict[str, Any], message: dict[str, Any]) -> None:
        HOOK_LOG.append(
            {
                "hook": "client_response",
                "scope": scope["type"],
                "message": message["type"],
                "status": message.get("status"),
                **_span_info(span),
            }
        )
        span.set_attribute("hook.send.type", message["type"])
        if raising:
            raise ValueError("client_response_hook failed")

    return {
        "server_request_hook": server_request_hook,
        "client_request_hook": client_request_hook,
        "client_response_hook": client_response_hook,
    }


# --------------------------------------------------------------------------- scopes and connections

DEFAULT_HEADERS = (
    ("host", "127.0.0.1:8000"),
    ("user-agent", "parity-client/1.0"),
    ("accept", "*/*"),
)


def _trace_headers(req: matrix.Req, ordinal: int) -> list[tuple[str, str]]:
    tid = f"{trace_id_for(ordinal):032x}"
    tp = f"00-{tid}-{PARENT_SPAN_ID}-"
    return {
        "": [],
        "sampled": [("traceparent", tp + "01")],
        "unsampled": [("traceparent", tp + "00")],
        "state": [("traceparent", tp + "01"), ("tracestate", matrix.TRACESTATE)],
        "baggage": [
            ("traceparent", tp + "01"),
            ("tracestate", matrix.TRACESTATE),
            ("baggage", matrix.BAGGAGE),
        ],
        "invalid": [("traceparent", "not-a-traceparent")],
        "state-only": [("tracestate", matrix.TRACESTATE)],
    }[req.trace]


def request_headers(req: matrix.Req, ordinal: int) -> list[tuple[str, str]]:
    headers = [(k, v) for k, v in DEFAULT_HEADERS if k not in req.drop_headers]
    headers += list(req.headers)
    headers += _trace_headers(req, ordinal)
    if req.body is not None:
        headers.append(("content-length", str(len(req.body))))
    return headers


def build_scope(req: matrix.Req, ordinal: int, state: dict[str, Any]) -> dict[str, Any]:
    path, _, query = req.target.partition("?")
    ws = req.via == "ws"
    scope: dict[str, Any] = {
        "type": "websocket" if ws else "http",
        "asgi": {"version": "3.0", "spec_version": "2.3"},
        "http_version": "1.1",
        "server": ("127.0.0.1", 8000),
        "client": ("127.0.0.1", 54321),
        "scheme": "ws" if ws else "http",
        "root_path": "",
        "path": urllib.parse.unquote(path),
        "raw_path": path.encode("ascii"),
        "query_string": query.encode("ascii"),
        "headers": [
            (k.encode("latin-1"), v.encode("latin-1")) for k, v in request_headers(req, ordinal)
        ],
        "state": dict(state),
    }
    if ws:
        scope["subprotocols"] = ["json"]
        scope["headers"] += [
            (b"upgrade", b"websocket"),
            (b"connection", b"upgrade"),
            (b"sec-websocket-version", b"13"),
        ]
    else:
        scope["method"] = req.method
    scope.update(req.scope)
    return {k: v for k, v in scope.items() if v is not None or k in ("server", "client")}


def mask_header(name: str, value: str) -> str:
    """File validators of StaticFiles/FileResponse follow the mtime of the checkout, which changes
    between the two sides' runs whenever the worktree is touched (rebase, formatter)."""
    return "<file-validator>" if name.lower() in ("etag", "last-modified") else value


def summarise(message: dict[str, Any]) -> dict[str, Any]:
    out: dict[str, Any] = {"type": message["type"]}
    if "headers" in message:
        out["headers"] = [
            [k.decode("latin-1"), mask_header(k.decode("latin-1"), v.decode("latin-1"))]
            for k, v in message["headers"]
        ]
    if "body" in message:
        out["body"] = message["body"][:160].decode("utf-8", "replace")
        out["body_len"] = len(message["body"])
    if "bytes" in message and message["bytes"] is not None:
        out["bytes"] = message["bytes"].hex()
    for key in (
        "status",
        "more_body",
        "trailers",
        "more_trailers",
        "code",
        "reason",
        "text",
        "subprotocol",
    ):
        if key in message:
            out[key] = message[key]
    return out


class HttpConn:
    """What uvicorn does around ``receive``/``send``: the body arrives in chunks, then ``receive``
    blocks until the response is complete (or the scenario disconnects): ``http.disconnect``."""

    def __init__(self, req: matrix.Req, scope: dict[str, Any]) -> None:
        body = req.body
        if body is None:
            self.parts = [b""]
        else:
            size = max(len(body) // req.chunks, 1)
            self.parts = [body[i : i + size] for i in range(0, len(body), size)] or [b""]
        self.i = 0
        self.mode = req.disconnect
        self.limit = int(self.mode.split(":")[1]) if self.mode.startswith("after-sends") else None
        self.strict = tuple(map(int, scope["asgi"]["spec_version"].split("."))) >= (2, 4)
        self.disconnected = self.mode == "before-body"
        self.closed = asyncio.Event()
        if self.disconnected:
            self.closed.set()
        self.messages: list[dict[str, Any]] = []
        self.expect_trailers = False

    async def receive(self) -> dict[str, Any]:
        if self.mode == "before-body":
            return {"type": "http.disconnect"}
        if self.i < len(self.parts):
            part = self.parts[self.i]
            self.i += 1
            return {"type": "http.request", "body": part, "more_body": self.i < len(self.parts)}
        if self.mode == "after-body":
            self.disconnected = True
            return {"type": "http.disconnect"}
        await self.closed.wait()
        return {"type": "http.disconnect"}

    async def send(self, message: dict[str, Any]) -> None:
        if self.disconnected:
            if self.strict:
                raise OSError("client disconnected")
            return
        self.messages.append(summarise(message))
        kind = message["type"]
        if kind == "http.response.start":
            self.expect_trailers = bool(message.get("trailers"))
        done = (
            kind == "http.response.body"
            and not message.get("more_body")
            and not self.expect_trailers
        ) or (kind == "http.response.trailers" and not message.get("more_trailers"))
        if self.limit is not None and len(self.messages) >= self.limit:
            self.disconnected = True
            done = True
        if done:
            self.closed.set()


class WsConn:
    def __init__(self, req: matrix.Req) -> None:
        self.queue: list[dict[str, Any]] = [{"type": "websocket.connect"}]
        for kind, payload in req.ws:
            self.queue.append(
                {
                    "type": "websocket.receive",
                    kind: payload.encode() if kind == "bytes" else payload,
                }
            )
        self.i = 0
        self.messages: list[dict[str, Any]] = []

    async def receive(self) -> dict[str, Any]:
        await asyncio.sleep(0)
        if self.i < len(self.queue):
            message = self.queue[self.i]
            self.i += 1
            return message
        return {"type": "websocket.disconnect", "code": 1000}

    async def send(self, message: dict[str, Any]) -> None:
        self.messages.append(summarise(message))


def describe_exception(exc: BaseException) -> dict[str, Any]:
    if isinstance(exc, BaseExceptionGroup):
        return {
            "type": type(exc).__qualname__,
            "message": str(exc)[:300],
            "group": [describe_exception(e) for e in exc.exceptions],
        }
    return {"type": f"{type(exc).__module__}.{type(exc).__qualname__}", "message": str(exc)[:300]}


async def run_asgi(
    app: Any, req: matrix.Req, ordinal: int, state: dict[str, Any]
) -> dict[str, Any]:
    scope = build_scope(req, ordinal, state)
    conn: HttpConn | WsConn = WsConn(req) if req.via == "ws" else HttpConn(req, scope)
    record: dict[str, Any] = {}
    try:
        await asyncio.wait_for(app(scope, conn.receive, conn.send), TIMEOUT_S)
    except TimeoutError:
        record["timeout"] = True
    except BaseException as exc:  # noqa: BLE001 - an escaping exception is an observation
        record["exception"] = describe_exception(exc)
    record["messages"] = conn.messages
    return record


async def run_httpx(app: Any, req: matrix.Req, ordinal: int) -> dict[str, Any]:
    import httpx

    record: dict[str, Any] = {}
    headers = request_headers(req, ordinal)
    async with httpx.AsyncClient(
        transport=httpx.ASGITransport(app=app), base_url="http://testserver"
    ) as client:
        try:
            resp = await asyncio.wait_for(
                client.request(req.method, req.target, headers=headers, content=req.body), TIMEOUT_S
            )
            record["httpx"] = {
                "status": resp.status_code,
                "headers": [[k, v] for k, v in resp.headers.multi_items()],
                "body": resp.text[:160],
                "body_len": len(resp.content),
            }
        except TimeoutError:
            record["timeout"] = True
        except BaseException as exc:  # noqa: BLE001
            record["exception"] = describe_exception(exc)
    return record


class Lifespan:
    """Drives the lifespan protocol of the instrumented app: startup first, shutdown last."""

    def __init__(self, app: Any) -> None:
        self.app = app
        self.inbox: asyncio.Queue[dict[str, Any]] = asyncio.Queue()
        self.events: list[str] = []
        self.state: dict[str, Any] = {}
        self.task: asyncio.Task[None] | None = None

    async def _wait(self, *kinds: str) -> None:
        for _ in range(2000):
            if any(e in kinds for e in self.events):
                return
            await asyncio.sleep(0.001)
        self.events.append("timeout")

    async def startup(self) -> None:
        scope = {
            "type": "lifespan",
            "asgi": {"version": "3.0", "spec_version": "2.0"},
            "state": self.state,
        }

        async def send(message: dict[str, Any]) -> None:
            self.events.append(message["type"])

        self.task = asyncio.create_task(self.app(scope, self.inbox.get, send))
        await self.inbox.put({"type": "lifespan.startup"})
        await self._wait("lifespan.startup.complete", "lifespan.startup.failed")

    async def shutdown(self) -> None:
        await self.inbox.put({"type": "lifespan.shutdown"})
        await self._wait("lifespan.shutdown.complete", "lifespan.shutdown.failed")
        assert self.task is not None
        await asyncio.wait_for(self.task, TIMEOUT_S)


# --------------------------------------------------------------------------- scenario


def _record_of(req: matrix.Req, ordinal: int, raw: dict[str, Any]) -> dict[str, Any]:
    out: dict[str, Any] = {"id": req.id, "ordinal": ordinal, "via": req.via}
    messages = raw.pop("messages", [])
    out.update(raw)
    if req.via == "ws":
        out["messages"] = messages
        return out
    start = next((m for m in messages if m["type"] == "http.response.start"), None)
    if start is not None:
        out["status"] = start["status"]
        out["headers"] = start.get("headers")
    bodies = [m for m in messages if m["type"] == "http.response.body"]
    out["body"] = "".join(m.get("body", "") for m in bodies)[:200]
    out["body_len"] = sum(m.get("body_len", 0) for m in bodies)
    out["messages"] = [
        {k: v for k, v in m.items() if k not in ("headers", "body")}
        | ({"h": len(m["headers"])} if "headers" in m else {})
        for m in messages
    ]
    return out


async def drive(
    app: Any, reqs: list[matrix.Req], first_ordinal: int, state: dict[str, Any]
) -> list[dict[str, Any]]:
    records: list[dict[str, Any]] = []
    i = 0
    while i < len(reqs):
        j = i + 1
        if reqs[i].group:
            while j < len(reqs) and reqs[j].group == reqs[i].group:
                j += 1
        batch = list(range(i, j))
        alone = len(batch) == 1  # concurrent requests all carry a traceparent: no ordinal to set

        async def one(k: int, alone: bool = alone) -> dict[str, Any]:
            req, ordinal = reqs[k], first_ordinal + k
            if alone:
                IDS.ordinal = ordinal
            raw = await (
                run_httpx(app, req, ordinal)
                if req.via == "httpx"
                else run_asgi(app, req, ordinal, state)
            )
            return _record_of(req, ordinal, raw)

        records += await asyncio.gather(*(one(k) for k in batch))
        i = j
    return records


def instrument_kwargs(scn: matrix.Scenario, provider: Any, meter_provider: Any) -> dict[str, Any]:
    kw: dict[str, Any] = {}
    if scn.kwargs.get("hooks"):
        kw.update(_make_hooks(scn.kwargs["hooks"]))
    if scn.family == "fastapi":
        for symbolic, name in (
            ("excluded_urls", "excluded_urls"),
            ("capture_request", "http_capture_headers_server_request"),
            ("capture_response", "http_capture_headers_server_response"),
            ("sanitize", "http_capture_headers_sanitize_fields"),
            ("exclude_spans", "exclude_spans"),
        ):
            if symbolic in scn.kwargs:
                kw[name] = scn.kwargs[symbolic]
    if scn.kwargs.get("explicit_providers", scn.instrument != "auto"):
        kw.update(tracer_provider=provider, meter_provider=meter_provider)
    return kw


def metrics_to_dict(data: Any) -> dict[str, Any]:
    return json.loads(data.to_json()) if data is not None else {}


class _LogCapture(logging.Handler):
    def __init__(self) -> None:
        super().__init__(logging.WARNING)
        self.records: list[dict[str, str]] = []

    def emit(self, record: logging.LogRecord) -> None:
        self.records.append(
            {"logger": record.name, "level": record.levelname, "message": record.getMessage()}
        )


async def scenario_main(scn: matrix.Scenario, result: dict[str, Any]) -> None:
    resource = Resource.create({"service.name": SERVICE})
    provider = target.make_tracer_provider(id_generator=IDS, resource=resource)
    trace.set_tracer_provider(provider)
    reader = InMemoryMetricReader()
    meter_provider = MeterProvider(metric_readers=[reader], resource=resource)
    metrics.set_meter_provider(meter_provider)

    module = target.fastapi() if scn.family == "fastapi" else target.starlette()
    instrumentor_cls = (
        module.FastAPIInstrumentor if scn.family == "fastapi" else module.StarletteInstrumentor
    )
    kwargs = instrument_kwargs(scn, provider, meter_provider)
    if scn.instrument == "auto":
        instrumentor_cls().instrument(**kwargs)
    app = apps.app_factory(scn.app)
    events: list[dict[str, Any]] = []

    def apply_manual() -> None:
        try:
            instrumentor_cls.instrument_app(app, **kwargs)
        except Exception as exc:  # noqa: BLE001 - stock refuses some re-instrumentations: an observation
            events.append({"event": "instrument_app", "error": describe_exception(exc)})

    if scn.instrument in ("manual", "double", "cycle"):
        apply_manual()
    if scn.instrument == "double":
        apply_manual()

    lifespan = Lifespan(app)
    await lifespan.startup()
    reqs = matrix.scenario_requests(scn)
    responses: list[dict[str, Any]] = []
    if scn.instrument == "cycle":
        ordinal = 1
        for phase in ("instrumented", "uninstrumented", "reinstrumented"):
            if phase == "uninstrumented":
                instrumentor_cls.uninstrument_app(app)
            elif phase == "reinstrumented":
                apply_manual()
            phase_reqs = [matrix.Req(**{**r.__dict__, "id": f"{r.id}@{phase}"}) for r in reqs]
            responses += await drive(app, phase_reqs, ordinal, lifespan.state)
            ordinal += len(phase_reqs)
    else:
        responses = await drive(app, reqs, 1, lifespan.state)
    IDS.ordinal = 0
    await lifespan.shutdown()

    result["responses"] = responses
    result["hooks"] = HOOK_LOG
    result["lifespan"] = lifespan.events
    result["events"] = events
    result["metrics"] = metrics_to_dict(reader.get_metrics_data())
    result["flush"] = bool(provider.force_flush(30000))
    provider.shutdown()


def main() -> int:
    name, out_path = sys.argv[1:3]
    scn = matrix.SCENARIOS[name]
    capture = _LogCapture()
    logging.getLogger().addHandler(capture)
    result: dict[str, Any] = {"target": target.TARGET, "scenario": name}
    try:
        asyncio.run(scenario_main(scn, result))
    except BaseException:  # noqa: BLE001 - reported by the harness as a crashed run
        result["error"] = traceback.format_exc()
    result["logs"] = capture.records
    with open(out_path, "w") as f:
        json.dump(result, f, default=repr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
