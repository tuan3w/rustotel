# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""ASGI applications of the parity battery, built identically in every subprocess.

``app_factory(kind)`` returns a fresh app:

``starlette``         Starlette, ~30 routes (mounts, websockets, lifespan, handlers), no middleware
``starlette_layered`` the same plus a stack of eight middleware layers (modelled on a production app)
``fastapi``           FastAPI, ~45 routes (routers, dependencies, validation, background tasks, ...)
``fastapi_layered``   the same plus that stack, in the same order
``fastapi_big``       FastAPI with about 630 synthetic routes (route lookup on every request)

FastAPI/Starlette are looked up on their modules at call time (``fastapi.FastAPI(...)``): the
auto-instrumentation replaces those module attributes and only sees the apps created afterwards.
Nothing here depends on time, randomness or the machine, so two interpreters build equal apps.
"""

import asyncio
import re
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Annotated, Any
from uuid import UUID

import fastapi
from fastapi import APIRouter, BackgroundTasks, Depends, Header, HTTPException
from fastapi.exceptions import RequestValidationError
from opentelemetry import baggage, trace
from pydantic import BaseModel, Field
from starlette import applications
from starlette.background import BackgroundTask
from starlette.datastructures import MutableHeaders
from starlette.exceptions import HTTPException as StarletteHTTPException
from starlette.middleware import Middleware
from starlette.middleware.cors import CORSMiddleware
from starlette.requests import Request
from starlette.responses import (
    FileResponse,
    JSONResponse,
    PlainTextResponse,
    RedirectResponse,
    Response,
    StreamingResponse,
)
from starlette.routing import Mount, Route, WebSocketRoute
from starlette.staticfiles import StaticFiles
from starlette.types import ASGIApp, Message, Receive, Scope, Send
from starlette.websockets import WebSocket, WebSocketDisconnect

STATIC_DIR = Path(__file__).resolve().parent / "static"
APP_KINDS = ("starlette", "starlette_layered", "fastapi", "fastapi_layered", "fastapi_big")
BIG_ROUTERS = 39
BIG_ROUTES_PER_ROUTER = 16


def _tracer() -> trace.Tracer:
    return trace.get_tracer("parity.app", "0.1")


class AppError(Exception):
    """Raised by routes and mapped to a 409 by a registered handler."""


# --------------------------------------------------------------------------- layered middleware
# Small equivalents of the middleware of a production FastAPI application: trace id header,
# in-flight request tracking, security headers, a layer that tags the span after the call and
# two layers that strip the Origin header.


def current_trace_id() -> str | None:
    span_context = trace.get_current_span().get_span_context()
    if not span_context.is_valid:
        return None
    return format(span_context.trace_id, "032x")


class ResponseTraceIdMiddleware:
    """Stamp X-Trace-Id on every HTTP response that carries an active trace."""

    def __init__(self, app: ASGIApp) -> None:
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http":
            await self.app(scope, receive, send)
            return

        async def send_with_trace(message: Message) -> None:
            if message["type"] == "http.response.start":
                trace_id = current_trace_id()
                if trace_id:
                    MutableHeaders(scope=message)["X-Trace-Id"] = trace_id
            await send(message)

        await self.app(scope, receive, send_with_trace)


class SpanProbeMiddleware:
    """What application middleware can observe of the server span.

    Sets one attribute before the app runs (must reach the exported span, after the request
    attributes) and reports span id, recording flag and kind in a response header.
    """

    def __init__(self, app: ASGIApp) -> None:
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http":
            await self.app(scope, receive, send)
            return
        span = trace.get_current_span()
        if span.is_recording():
            span.set_attribute("probe.early", True)

        async def send_with_probe(message: Message) -> None:
            if message["type"] == "http.response.start":
                current = trace.get_current_span()
                kind = getattr(current, "kind", None)
                probe = (
                    f"{current.get_span_context().span_id:016x};{current.is_recording()};"
                    f"{getattr(kind, 'name', kind)}"
                )
                MutableHeaders(scope=message)["X-Probe-Span"] = probe
            await send(message)

        await self.app(scope, receive, send_with_probe)


_active_requests: dict[int, Scope] = {}


class InFlightRequestsMiddleware:
    def __init__(self, app: ASGIApp) -> None:
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http":
            await self.app(scope, receive, send)
            return
        key = id(scope)
        _active_requests[key] = scope
        try:
            await self.app(scope, receive, send)
        finally:
            _active_requests.pop(key, None)


class WebSocketCORSBypassMiddleware:
    def __init__(self, app: ASGIApp) -> None:
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] == "websocket":
            scope["headers"] = [(n, v) for n, v in scope["headers"] if n != b"origin"]
        await self.app(scope, receive, send)


class AssetCORSMiddleware:
    _PATH = re.compile(r"^/api/v1/media/external/items/[^/]+/snapshot$")

    def __init__(self, app: ASGIApp) -> None:
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http" or not self._PATH.match(scope["path"]):
            await self.app(scope, receive, send)
            return
        if scope["method"] == "OPTIONS":
            await PlainTextResponse(
                "", status_code=204, headers={"Access-Control-Allow-Origin": "*"}
            )(scope, receive, send)
            return
        scope["headers"] = [(n, v) for n, v in scope["headers"] if n != b"origin"]

        async def send_with_origin(message: Message) -> None:
            if message["type"] == "http.response.start":
                headers = [*message.get("headers", []), (b"access-control-allow-origin", b"*")]
                if not any(n.lower() == b"cache-control" for n, _ in headers):
                    headers.append((b"cache-control", b"no-store"))
                message["headers"] = headers
            await send(message)

        await self.app(scope, receive, send_with_origin)


_UUID_SEGMENT = re.compile(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$", re.I)


class LateAttributesMiddleware:
    """Tags the span AFTER ``await self.app(...)``: with the stock instrumentation the server span
    is already ended by then (it ends with the last response body), so these attributes must NOT
    be exported."""

    def __init__(self, app: ASGIApp) -> None:
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http":
            await self.app(scope, receive, send)
            return
        path = scope.get("path", "")
        status_code = 500

        async def send_wrapper(message: Message) -> None:
            nonlocal status_code
            if message["type"] == "http.response.start":
                status_code = message.get("status", 500)
            await send(message)

        await self.app(scope, receive, send_wrapper)
        if not path.startswith("/api/v1/tagged"):
            return
        span = trace.get_current_span()
        if not span.is_recording():
            return
        span.set_attribute("app.api.surface", "tagged")
        template = "/".join("{id}" if _UUID_SEGMENT.match(p) else p for p in path.split("/"))
        span.set_attribute("app.http.route_template", template)
        span.set_attribute("app.http.status_class", f"{status_code // 100}xx")


class SecurityHeadersMiddleware:
    _HEADERS = (
        (b"x-content-type-options", b"nosniff"),
        (b"referrer-policy", b"no-referrer"),
        (b"strict-transport-security", b"max-age=31536000; includeSubDomains"),
    )

    def __init__(self, app: ASGIApp) -> None:
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http":
            await self.app(scope, receive, send)
            return

        async def send_with_headers(message: Message) -> None:
            if message["type"] == "http.response.start":
                headers = list(message.get("headers", []))
                present = {n.lower() for n, _ in headers}
                headers.extend(h for h in self._HEADERS if h[0] not in present)
                message["headers"] = headers
            await send(message)

        await self.app(scope, receive, send_with_headers)


# Outermost first: the reverse of the ``add_middleware`` calls of the application they model.
_LAYERED_STACK: tuple[tuple[Any, dict[str, Any]], ...] = (
    (SecurityHeadersMiddleware, {}),
    (SpanProbeMiddleware, {}),
    (LateAttributesMiddleware, {}),
    (AssetCORSMiddleware, {}),
    (WebSocketCORSBypassMiddleware, {}),
    (InFlightRequestsMiddleware, {}),
    (ResponseTraceIdMiddleware, {}),
    (
        CORSMiddleware,
        {
            "allow_origins": ["https://app.example"],
            "allow_credentials": True,
            "allow_methods": ["*"],
            "allow_headers": ["*"],
            "expose_headers": ["*", "X-Trace-Id"],
            "max_age": 3600,
        },
    ),
)


# --------------------------------------------------------------------------- shared handlers


async def h_root(request: Request) -> Response:
    return JSONResponse({"ok": True, "state": getattr(request.state, "started", None)})


async def h_ping(request: Request) -> Response:
    return PlainTextResponse("pong")


async def h_users(request: Request) -> Response:
    return JSONResponse({"name": request.path_params["name"]})


async def h_uuid(request: Request) -> Response:
    return JSONResponse({"uid": str(request.path_params["uid"])})


async def h_files(request: Request) -> Response:
    return JSONResponse({"path": request.path_params["file_path"]})


async def h_range(request: Request) -> Response:
    return JSONResponse(dict(request.path_params))


async def h_echo(request: Request) -> Response:
    body = await request.body()
    return JSONResponse({"len": len(body), "baggage": dict(baggage.get_all())})


async def h_children(request: Request) -> Response:
    """Five child spans created by the application itself, nested and sequential."""
    tracer = _tracer()
    with tracer.start_as_current_span(
        "db.query",
        kind=trace.SpanKind.CLIENT,
        attributes={"db.system": "sqlite", "db.statement": "SELECT 1"},
    ) as span:
        span.add_event("row", {"n": 1})
        await asyncio.sleep(0)
        with tracer.start_as_current_span("db.fetch") as fetch:
            fetch.set_attribute("rows", 3)
    with tracer.start_as_current_span("render") as render:
        render.set_attribute("q", request.query_params.get("q", ""))
        render.set_status(trace.Status(trace.StatusCode.OK))
    with tracer.start_as_current_span("cache.set", kind=trace.SpanKind.PRODUCER):
        pass
    with tracer.start_as_current_span("audit") as audit:
        audit.set_attribute("enduser.id", "user-42")
        trace.get_current_span().set_attribute("late.child", 1)
    trace.get_current_span().set_attribute("enduser.id", "user-42")
    return JSONResponse({"children": 5})


def h_sync(request: Request) -> Response:
    with _tracer().start_as_current_span("sync.work", attributes={"thread": "pool"}):
        pass
    return JSONResponse({"name": request.path_params.get("name")})


async def h_boom(request: Request) -> Response:
    with _tracer().start_as_current_span("about-to-fail"):
        pass
    raise RuntimeError("kaboom")


async def h_http_error(request: Request) -> Response:
    raise StarletteHTTPException(418, "teapot", headers={"x-teapot": "1"})


async def h_custom_error(request: Request) -> Response:
    raise AppError("custom failure")


async def h_redirect(request: Request) -> Response:
    return RedirectResponse("/ping")


async def h_slash(request: Request) -> Response:
    return PlainTextResponse("slash")


async def h_empty(request: Request) -> Response:
    return Response(status_code=204)


async def h_stream(request: Request) -> Response:
    async def chunks():
        for i in range(3):
            await asyncio.sleep(0)
            yield f"chunk-{i};".encode()

    return StreamingResponse(chunks(), media_type="text/plain")


async def h_stream_fail(request: Request) -> Response:
    """Fails after the response has started: status and headers are already sent."""

    async def chunks():
        yield b"first;"
        await asyncio.sleep(0)
        raise RuntimeError("stream died")

    return StreamingResponse(chunks(), media_type="text/plain")


async def h_stream_forever(request: Request) -> Response:
    async def chunks():
        i = 0
        while True:
            await asyncio.sleep(0)
            yield f"tick-{i};".encode()
            i += 1

    return StreamingResponse(chunks(), media_type="text/plain")


async def h_file(request: Request) -> Response:
    return FileResponse(STATIC_DIR / "hello.txt", filename="hello.txt")


def notify(msg: str) -> None:
    with _tracer().start_as_current_span("bg.work", attributes={"msg": msg}):
        pass


async def h_background(request: Request) -> Response:
    return JSONResponse({"queued": True}, background=BackgroundTask(notify, "starlette"))


async def h_headers(request: Request) -> Response:
    return JSONResponse(
        {"seen": request.headers.get("x-custom-request")},
        headers={
            "x-custom-response": "one",
            "x-secret": "hunter2",
            "x-multi": "a",
            "set-cookie": "session=abc; HttpOnly",
        },
    )


async def h_search(request: Request) -> Response:
    return JSONResponse(dict(request.query_params))


async def h_baggage(request: Request) -> Response:
    return JSONResponse(dict(baggage.get_all()))


async def h_disconnect_body(request: Request) -> Response:
    await request.body()
    return PlainTextResponse("read")


async def h_wait_disconnect(request: Request) -> Response:
    for _ in range(50):
        if await request.is_disconnected():
            return PlainTextResponse("gone")
        await asyncio.sleep(0)
    return PlainTextResponse("still-there")


async def ws_echo(websocket: WebSocket) -> None:
    await websocket.accept()
    try:
        while True:
            text = await websocket.receive_text()
            if text == "bye":
                await websocket.close(code=1000)
                return
            await websocket.send_text(f"echo:{text}")
    except WebSocketDisconnect:
        return


async def ws_reject(websocket: WebSocket) -> None:
    await websocket.close(code=1008)


async def ws_room(websocket: WebSocket) -> None:
    await websocket.accept(subprotocol="json")
    with _tracer().start_as_current_span("ws.work"):
        await websocket.send_json(dict(websocket.path_params))
    await websocket.close(code=1001)


async def ws_crash(websocket: WebSocket) -> None:
    await websocket.accept()
    await websocket.send_text("before")
    raise RuntimeError("ws exploded")


async def ws_deny(websocket: WebSocket) -> None:
    await websocket.send_denial_response(JSONResponse({"denied": True}, status_code=403))


async def raw_app(scope: Scope, receive: Receive, send: Send) -> None:
    """Hand-written ASGI app (mounted under /raw): every response shape the middleware handles."""
    if scope["type"] == "websocket":
        message = await receive()
        assert message["type"] == "websocket.connect"
        await send({"type": "websocket.accept"})
        await send({"type": "websocket.send", "bytes": b"raw"})
        await send({"type": "websocket.close", "code": 1001})
        return
    path = scope["path"].removeprefix(scope.get("root_path", ""))
    head = [(b"content-type", b"text/plain")]
    if path == "/trailers":
        await send(
            {"type": "http.response.start", "status": 200, "headers": head, "trailers": True}
        )
        await send({"type": "http.response.body", "body": b"with trailers"})
        await send({"type": "http.response.trailers", "headers": [(b"x-checksum", b"abc")]})
    elif path == "/trailers-more":
        await send(
            {"type": "http.response.start", "status": 200, "headers": head, "trailers": True}
        )
        await send({"type": "http.response.body", "body": b"x"})
        await send(
            {"type": "http.response.trailers", "headers": [(b"a", b"1")], "more_trailers": True}
        )
        await send({"type": "http.response.trailers", "headers": [(b"b", b"2")]})
    elif path == "/chunked":
        await send({"type": "http.response.start", "status": 200, "headers": head})
        for part in (b"a", b"b"):
            await send({"type": "http.response.body", "body": part, "more_body": True})
        await send({"type": "http.response.body", "body": b"c"})
    elif path == "/nobody":
        await send({"type": "http.response.start", "status": 200, "headers": head})
    elif path == "/no-headers":
        await send({"type": "http.response.start", "status": 200})
        await send({"type": "http.response.body", "body": b"bare"})
    elif path == "/crash-after-start":
        await send({"type": "http.response.start", "status": 200, "headers": head})
        raise RuntimeError("crashed after response start")
    elif path == "/crash-before-start":
        raise ValueError("crashed before response start")
    elif path == "/bad-content-length":
        headers = [(b"content-length", b"abc"), (b"content-length", b"3")]
        await send({"type": "http.response.start", "status": 200, "headers": headers})
        await send({"type": "http.response.body", "body": b"abc"})
    elif path == "/content-length":
        await send(
            {"type": "http.response.start", "status": 200, "headers": [(b"content-length", b"5")]}
        )
        await send({"type": "http.response.body", "body": b"12345"})
    elif path.startswith("/status/"):
        status = int(path.rsplit("/", 1)[1])
        await send({"type": "http.response.start", "status": status, "headers": head})
        await send({"type": "http.response.body", "body": b"s"})
    elif path == "/echo-chunks":
        size = 0
        while True:
            message = await receive()
            if message["type"] != "http.request":
                break
            size += len(message.get("body", b""))
            if not message.get("more_body"):
                break
        await send({"type": "http.response.start", "status": 200, "headers": head})
        await send({"type": "http.response.body", "body": str(size).encode()})
    else:
        await send({"type": "http.response.start", "status": 404, "headers": head})
        await send({"type": "http.response.body", "body": b"raw 404"})


async def custom_error_handler(request: Request, exc: AppError) -> Response:
    return JSONResponse({"error": str(exc), "path": request.url.path}, status_code=409)


async def http_exception_handler(request: Request, exc: StarletteHTTPException) -> Response:
    headers = dict(getattr(exc, "headers", None) or {})
    headers["x-handled-by"] = "custom"
    return JSONResponse({"error": exc.detail, "status": exc.status_code}, exc.status_code, headers)


async def validation_exception_handler(request: Request, exc: RequestValidationError) -> Response:
    return JSONResponse({"error": "validation", "loc": [e["loc"] for e in exc.errors()]}, 422)


async def general_exception_handler(request: Request, exc: Exception) -> Response:
    """Like the production app's: answers from ServerErrorMiddleware and stamps the trace id itself."""
    headers = {"X-Trace-Id": trace_id} if (trace_id := current_trace_id()) else {}
    return JSONResponse({"error": "internal", "type": type(exc).__name__}, 500, headers)


@asynccontextmanager
async def lifespan(app: Any):
    with _tracer().start_as_current_span("app.startup"):
        pass
    yield {"started": True}
    with _tracer().start_as_current_span("app.shutdown"):
        pass


# (path, endpoint, methods): served by both frameworks through plain Starlette routes.
_COMMON_ROUTES = (
    ("/", h_root, ["GET"]),
    ("/ping", h_ping, ["GET"]),
    ("/users/{name}", h_users, ["GET"]),
    ("/uuid/{uid:uuid}", h_uuid, ["GET"]),
    ("/files/{file_path:path}", h_files, ["GET"]),
    ("/range/{lo:int}-{hi:int}", h_range, ["GET"]),
    ("/ver/v{major:int}.{minor:int}/info", h_range, ["GET"]),
    ("/echo", h_echo, ["POST"]),
    ("/children", h_children, ["GET"]),
    ("/sync/{name}", h_sync, ["GET"]),
    ("/boom", h_boom, ["GET"]),
    ("/http-error", h_http_error, ["GET"]),
    ("/custom-error", h_custom_error, ["GET"]),
    ("/redirect", h_redirect, ["GET"]),
    ("/slash/", h_slash, ["GET"]),
    ("/empty", h_empty, ["GET", "DELETE"]),
    ("/stream", h_stream, ["GET"]),
    ("/stream-fail", h_stream_fail, ["GET"]),
    ("/stream-forever", h_stream_forever, ["GET"]),
    ("/file", h_file, ["GET"]),
    ("/background", h_background, ["GET"]),
    ("/headers", h_headers, ["GET"]),
    ("/search", h_search, ["GET"]),
    ("/baggage", h_baggage, ["GET"]),
    ("/disconnect-body", h_disconnect_body, ["POST"]),
    ("/wait-disconnect", h_wait_disconnect, ["GET"]),
)

_WS_ROUTES = (
    ("/ws/echo", ws_echo),
    ("/ws/reject", ws_reject),
    ("/ws/room/{room}/{uid:int}", ws_room),
    ("/ws/crash", ws_crash),
    ("/ws/deny", ws_deny),
)


def _starlette_routes() -> list[Any]:
    routes: list[Any] = [Route(p, e, methods=m) for p, e, m in _COMMON_ROUTES]
    routes += [
        Route("/items/{item_id:int}", item_endpoint, methods=["GET"]),
        Route("/api/v1/items/{item_id:int}", h_range, methods=["GET"]),
        Route("/api/v1/tagged/orders/{order_id}", h_range, methods=["GET"]),
        Route("/api/v1/auth/login", h_empty, methods=["POST"]),
        Route("/api/v1/media/external/items/{cam}/snapshot", h_range, methods=["GET"]),
    ]
    routes += [WebSocketRoute(p, e) for p, e in _WS_ROUTES]
    routes += [
        Mount("/static", app=StaticFiles(directory=STATIC_DIR), name="static"),
        Mount("/raw", app=raw_app),
        Mount("/sub", app=_sub_starlette()),
    ]
    return routes


async def item_endpoint(request: Request) -> Response:
    return JSONResponse(
        {"item_id": request.path_params["item_id"], "q": request.query_params.get("q")}
    )


def _sub_starlette() -> Any:
    async def sub_item(request: Request) -> Response:
        with _tracer().start_as_current_span("sub.work"):
            return JSONResponse({"sub": request.path_params["x"]})

    return applications.Starlette(
        routes=[Route("/items/{x}", sub_item), Route("/boom", h_boom), Route("/", h_root)]
    )


def build_starlette(layered: bool) -> Any:
    return applications.Starlette(
        routes=_starlette_routes(),
        middleware=[Middleware(cls, **kw) for cls, kw in _LAYERED_STACK] if layered else [],
        exception_handlers={
            AppError: custom_error_handler,
            StarletteHTTPException: http_exception_handler,
            **({Exception: general_exception_handler} if layered else {}),
        },
        lifespan=lifespan,
    )


# --------------------------------------------------------------------------- FastAPI


class Item(BaseModel):
    name: str
    qty: int = Field(ge=0)


async def require_token(x_token: Annotated[str | None, Header()] = None) -> str:
    if x_token != "ok":
        raise HTTPException(401, "bad token", headers={"WWW-Authenticate": "Bearer"})
    return x_token


def crashing_dependency() -> None:
    raise ValueError("dependency exploded")


async def session_dependency():
    with _tracer().start_as_current_span("dep.session"):
        yield "session"
    trace.get_current_span().set_attribute("dep.closed", True)


def notify_sync(msg: str) -> None:
    notify(msg)


async def notify_async(msg: str) -> None:
    await asyncio.sleep(0)
    notify(msg)


def _fastapi_native(app: Any) -> None:
    @app.get("/items/{item_id}")
    async def item(item_id: int, q: str | None = None, limit: int = 10):
        with _tracer().start_as_current_span("item.load") as span:
            span.set_attribute("item.id", item_id)
        return {"item_id": item_id, "q": q, "limit": limit}

    @app.post("/validate")
    async def validate(item: Item):
        return {"name": item.name, "qty": item.qty}

    @app.get("/dep/ok")
    async def dep_ok(
        token: Annotated[str, Depends(require_token)],
        s: Annotated[str, Depends(session_dependency)],
    ):
        return {"token": token, "session": s}

    @app.get("/dep/fail", dependencies=[Depends(require_token)])
    async def dep_fail():
        return {"unreachable": True}

    @app.get("/dep/crash", dependencies=[Depends(crashing_dependency)])
    async def dep_crash():
        return {"unreachable": True}

    @app.get("/bg")
    async def bg(tasks: BackgroundTasks):
        tasks.add_task(notify_sync, "sync")
        tasks.add_task(notify_async, "async")
        return {"queued": 2}

    @app.get("/sync-fastapi/{name}")
    def sync_fastapi(name: str):
        with _tracer().start_as_current_span("sync.fastapi"):
            return {"name": name}

    @app.get("/typed/{flag}")
    async def typed(flag: bool, n: float = 1.5):
        return {"flag": flag, "n": n}

    @app.put("/items/{item_id}")
    async def put_item(item_id: int, item: Item):
        return {"item_id": item_id, **item.model_dump()}

    @app.get("/uuid-typed/{uid}")
    async def uuid_typed(uid: UUID):
        return {"uid": str(uid)}


def _fastapi_routers(app: Any) -> None:
    items = APIRouter(prefix="/items", tags=["items"])

    @items.get("/{item_id}")
    async def item(item_id: int):
        return {"item_id": item_id}

    @items.get("/{item_id}/snapshot")
    async def snapshot(item_id: int):
        return PlainTextResponse(f"snap-{item_id}")

    projects = APIRouter(prefix="/projects/{project_id}")
    projects.include_router(items)  # nested twice: also /projects/{project_id}/items/{item_id}

    tagged = APIRouter(prefix="/tagged")

    @tagged.get("/orders/{order_id}")
    async def order(order_id: str):
        return {"order_id": order_id}

    @tagged.get("/ping")
    async def tagged_ping():
        return {"tagged": True}

    auth = APIRouter(prefix="/auth")

    @auth.post("/login")
    async def login():
        return {"login": "form"}

    @auth.post("/tagged/refresh")
    async def refresh():
        return {"refreshed": True}

    media = APIRouter(prefix="/media/external")

    @media.get("/items/{cam}/snapshot")
    async def asset_snapshot(cam: str):
        return PlainTextResponse(f"asset-{cam}")

    secure = APIRouter(prefix="/secure", dependencies=[Depends(require_token)])

    @secure.get("/data")
    async def secure_data():
        return {"secure": True}

    v1 = APIRouter(prefix="/api/v1")
    for router in (items, projects, tagged, auth, media, secure):
        v1.include_router(router)
    app.include_router(v1)


def _sub_fastapi() -> Any:
    sub = fastapi.FastAPI(title="sub")

    @sub.get("/items/{x}")
    async def sub_item(x: int):
        with _tracer().start_as_current_span("sub.work"):
            return {"sub": x}

    @sub.get("/boom")
    async def sub_boom():
        raise RuntimeError("sub kaboom")

    @sub.get("/")
    async def sub_root():
        return {"sub": "root"}

    return sub


def build_fastapi(layered: bool) -> Any:
    app = fastapi.FastAPI(
        title="parity", version="0.1.0", lifespan=lifespan, redirect_slashes=not layered
    )
    for cls, kw in reversed(_LAYERED_STACK) if layered else ():
        app.add_middleware(cls, **kw)  # add_middleware prepends: the last added is the outermost
    app.add_exception_handler(AppError, custom_error_handler)
    app.add_exception_handler(StarletteHTTPException, http_exception_handler)
    app.add_exception_handler(RequestValidationError, validation_exception_handler)
    if layered:
        app.add_exception_handler(Exception, general_exception_handler)
    # typed FastAPI routes first: /items/{item_id} etc. must not be shadowed by the plain routes
    _fastapi_native(app)
    for path, endpoint, methods in _COMMON_ROUTES:
        app.add_route(path, endpoint, methods=methods)
    for path, ws_endpoint in _WS_ROUTES:
        app.router.add_websocket_route(path, ws_endpoint)
    _fastapi_routers(app)
    app.mount("/static", StaticFiles(directory=STATIC_DIR), name="static")
    app.mount("/raw", raw_app)
    app.mount("/sub", _sub_fastapi())
    app.mount("/sub2", _sub_starlette())
    return app


# --------------------------------------------------------------------------- about 630 routes


async def big_handler(request: Request):
    return JSONResponse(dict(request.path_params) | {"path": request.url.path})


def build_fastapi_big() -> Any:
    """39 routers x 16 routes + 4 more: ``/m00/...`` .. ``/m38/...`` with path params."""
    app = fastapi.FastAPI(docs_url=None, redoc_url=None, openapi_url=None)
    for n in range(BIG_ROUTERS):
        router = APIRouter(prefix=f"/m{n:02d}")
        router.add_api_route("/", big_handler, methods=["GET"])
        for k in range(BIG_ROUTES_PER_ROUTER - 1):
            suffix = ("/{id}", "/{id}/sub", "/{id}/sub/{sid}", "/{id:int}/n", "/static-{k}")[k % 5]
            router.add_api_route(
                f"/r{k}{suffix}".replace("{k}", str(k)), big_handler, methods=["GET"]
            )
        app.include_router(router)
    app.add_api_route("/", big_handler, methods=["GET"])
    app.add_api_route("/ping", big_handler, methods=["GET"])
    app.add_api_route("/big/first", big_handler, methods=["GET"])
    app.add_api_route("/big/last", big_handler, methods=["GET"])
    return app


def app_factory(kind: str) -> Any:
    if kind == "starlette":
        return build_starlette(layered=False)
    if kind == "starlette_layered":
        return build_starlette(layered=True)
    if kind == "fastapi":
        return build_fastapi(layered=False)
    if kind == "fastapi_layered":
        return build_fastapi(layered=True)
    if kind == "fastapi_big":
        return build_fastapi_big()
    raise ValueError(f"unknown app kind {kind!r}; one of {APP_KINDS}")
