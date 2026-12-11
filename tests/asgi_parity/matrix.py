# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""What the battery runs: request kinds (``Req``) and the scenario matrix (``Scenario``).

A scenario is one subprocess per side: an app kind, how it is instrumented, the environment and the
list of requests driven through it in order. Semconv modes and configurations are process-wide
(read once at import or first use), hence one scenario each.
"""

from __future__ import annotations

import uuid
from dataclasses import dataclass, field
from typing import Any

UUID_A = str(uuid.UUID(int=0x1234567890ABCDEF1234567890ABCDEF))
SEMCONV_MODES = ("", "http", "http/dup")  # OTEL_SEMCONV_STABILITY_OPT_IN: unset / new only / both

BAGGAGE = "user=alice,tenant=t1;prop=1,odd%20key=a%2Cb"
TRACESTATE = "congo=t61rcWkgMzE,rojo=00f067aa0ba902b7"


@dataclass(frozen=True)
class Req:
    """One request. ``trace`` selects the propagation headers the driver adds (trace ids embed the
    request ordinal, which is how exported spans are matched back to requests):

    ``""`` none (root span) | ``sampled`` | ``unsampled`` | ``state`` (+tracestate) |
    ``baggage`` (+tracestate+baggage) | ``invalid`` (garbage traceparent) | ``state-only``.

    ``disconnect``: ``""`` | ``before-body`` | ``after-body`` | ``after-sends:N``.
    ``via``: ``asgi`` hand-built scope | ``httpx`` through ``httpx.ASGITransport`` | ``ws``.
    ``group``: consecutive requests sharing a non-empty group run concurrently.
    """

    id: str
    method: str = "GET"
    target: str = "/"
    headers: tuple[tuple[str, str], ...] = ()
    drop_headers: tuple[str, ...] = ()
    body: bytes | None = None
    chunks: int = 1
    trace: str = ""
    disconnect: str = ""
    via: str = "asgi"
    scope: dict[str, Any] = field(default_factory=dict)
    ws: tuple[tuple[str, str], ...] = ()  # client script: ("text"|"bytes", payload)
    group: str = ""
    only: tuple[
        str, ...
    ] = ()  # app families this request applies to ("fastapi", "starlette"); () = all


def _r(id: str, target: str = "/", method: str = "GET", **kw: Any) -> Req:
    return Req(id=id, method=method, target=target, **kw)


def _common() -> list[Req]:
    r = _r
    out: list[Req] = [
        r("root", "/"),
        r("ping", "/ping"),
        r("ping-head", "/ping", "HEAD"),
        r("ping-options", "/ping", "OPTIONS"),
        r("ping-post-405", "/ping", "POST"),
        r("not-found", "/nope"),
        r("not-found-deep", "/a/b/c/d?x=1"),
        r("items", "/items/42?q=hello%20world&limit=5", trace="sampled"),
        r("items-non-int", "/items/abc"),
        r("items-patch-405", "/items/1", "PATCH"),
        r("users", "/users/alice"),
        r("users-encoded", "/users/a%20b"),
        r("users-unicode", "/users/%C3%A9l%C3%A8ve?n=%E2%82%AC"),
        r("uuid", f"/uuid/{UUID_A}"),
        r("uuid-bad", "/uuid/not-a-uuid"),
        r("files-path", "/files/a/b/c.txt"),
        r("files-empty", "/files/"),
        r("range", "/range/3-9"),
        r("version", "/ver/v1.2/info"),
        r(
            "echo",
            "/echo",
            "POST",
            body=b'{"a":1}',
            headers=(("content-type", "application/json"),),
            trace="baggage",
        ),
        r("echo-chunked-body", "/echo", "POST", body=b"x" * 5000, chunks=4),
        r("echo-empty", "/echo", "POST", body=b""),
        r("children", "/children?q=x", trace="sampled"),
        r("children-root", "/children"),
        r("children-unsampled", "/children", trace="unsampled"),
        r("sync", "/sync/abc"),
        r("boom", "/boom"),
        r("boom-traced", "/boom", trace="state"),
        r("http-error", "/http-error"),
        r("custom-error", "/custom-error"),
        r("redirect", "/redirect"),
        r("slash-redirect", "/slash"),
        r("slash-exact", "/slash/"),
        r("empty-204", "/empty"),
        r("empty-delete", "/empty", "DELETE"),
        r("stream", "/stream"),
        r("stream-fail", "/stream-fail"),
        r("stream-disconnect", "/stream-forever", disconnect="after-sends:3"),
        r(
            "stream-disconnect-spec24",
            "/stream-forever",
            disconnect="after-sends:3",
            scope={"asgi": {"version": "3.0", "spec_version": "2.4"}},
        ),
        r("file", "/file"),
        r("file-head", "/file", "HEAD"),
        r("background", "/background", trace="sampled"),
        r(
            "headers",
            "/headers",
            headers=(
                ("x-custom-request", "a"),
                ("x-custom-request", "b"),
                ("x-secret", "hunter2"),
                ("authorization", "Bearer abc"),
                ("cookie", "session=1; theme=dark"),
                ("content-type", "text/plain"),
            ),
        ),
        r("search", "/search?q=1&sig=SECRET&X-Goog-Signature=zz&AWSAccessKeyId=AKIA&token=ok"),
        r(
            "search-sigv4",
            "/search?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIA%2F20261101%2Fus-east-1%2Fs3%2Faws4_request"
            "&X-Amz-Security-Token=tok&X-Amz-Signature=abc&q=1",
        ),
        r("search-encoded-secret", "/search?%53ignature=a%26q%3D1&x=b%61r&Signature%3Dz"),
        r("baggage", "/baggage", trace="baggage"),
        r("disconnect-body", "/disconnect-body", "POST", body=b"abc", disconnect="before-body"),
        r("wait-disconnect", "/wait-disconnect", disconnect="after-body"),
        r("wait-connected", "/wait-disconnect"),
        r("static", "/static/hello.txt"),
        r("static-json", "/static/data.json"),
        r("static-nested", "/static/sub/inner.txt"),
        r("static-missing", "/static/missing.txt"),
        r("static-head", "/static/hello.txt", "HEAD"),
        r("static-redirect", "/static"),
        r("sub-item", "/sub/items/7", trace="sampled"),
        r("sub-root", "/sub/"),
        r("sub-boom", "/sub/boom"),
        r("sub-missing", "/sub/nothing/here"),
        r("api-item", "/api/v1/items/5"),
        r("api-item-nested", "/api/v1/projects/3/items/5"),
        r("api-tagged-order", f"/api/v1/tagged/orders/{UUID_A}"),
        r("api-auth-login", "/api/v1/auth/login", "POST", body=b"{}"),
        r("api-asset-snapshot", "/api/v1/media/external/items/c1/snapshot"),
        r(
            "api-asset-preflight",
            "/api/v1/media/external/items/c1/snapshot",
            "OPTIONS",
            headers=(
                ("origin", "https://partner.example"),
                ("access-control-request-method", "GET"),
            ),
        ),
        r(
            "cors-preflight",
            "/api/v1/items/5",
            "OPTIONS",
            headers=(("origin", "https://app.example"), ("access-control-request-method", "GET")),
        ),
        r("cors-simple", "/ping", headers=(("origin", "https://app.example"),)),
        r("cors-denied-origin", "/ping", headers=(("origin", "https://evil.example"),)),
        # raw ASGI app mounted under /raw: every response shape the middleware handles
        r("raw-trailers", "/raw/trailers"),
        r("raw-trailers-more", "/raw/trailers-more"),
        r("raw-chunked", "/raw/chunked"),
        r("raw-nobody", "/raw/nobody"),
        r("raw-no-headers", "/raw/no-headers"),
        r("raw-crash-after-start", "/raw/crash-after-start"),
        r("raw-crash-before-start", "/raw/crash-before-start"),
        r("raw-bad-content-length", "/raw/bad-content-length"),
        r("raw-content-length", "/raw/content-length"),
        r("raw-echo-chunks", "/raw/echo-chunks", "POST", body=b"y" * 3000, chunks=3),
        r("raw-missing", "/raw/whatever"),
    ]
    for code in (99, 100, 101, 200, 204, 301, 304, 399, 400, 404, 499, 500, 503, 599, 600):
        out.append(r(f"raw-status-{code}", f"/raw/status/{code}"))
    out += [
        # websockets
        r(
            "ws-echo",
            "/ws/echo?room=1",
            via="ws",
            ws=(("text", "hi"), ("text", "there"), ("text", "bye")),
        ),
        r("ws-echo-bytes", "/ws/echo", via="ws", ws=(("text", "hi"), ("bytes", "binary"))),
        r("ws-echo-disconnect", "/ws/echo", via="ws", ws=(("text", "one"),), trace="sampled"),
        r("ws-reject", "/ws/reject", via="ws"),
        r("ws-room", "/ws/room/blue/7", via="ws", trace="baggage"),
        r("ws-crash", "/ws/crash", via="ws"),
        r("ws-deny", "/ws/deny", via="ws", scope={"extensions": {"websocket.http.response": {}}}),
        r("ws-missing", "/ws/nope", via="ws"),
        r("ws-raw", "/raw/socket", via="ws"),
        # scope shapes
        r("scope-https", "/ping", scope={"scheme": "https", "server": ("127.0.0.1", 443)}),
        r("scope-ipv6", "/ping", scope={"server": ("::1", 8000), "client": ("::1", 40000)}),
        r("scope-unix-socket", "/ping", scope={"server": ("/run/app.sock", None), "client": None}),
        r("scope-no-server-no-client", "/ping", scope={"server": None, "client": None}),
        r("scope-http2", "/ping", scope={"http_version": "2"}),
        r("scope-http10", "/ping", scope={"http_version": "1.0"}),
        r("scope-no-host-header", "/ping", drop_headers=("host",)),
        r("scope-no-user-agent", "/ping", drop_headers=("user-agent",)),
        r(
            "scope-host-credentials",
            "/ping",
            headers=(("host", "user:secret@example.com:8080"),),
            drop_headers=("host",),
        ),
        r(
            "scope-host-port-80",
            "/ping",
            headers=(("host", "example.com"),),
            drop_headers=("host",),
            scope={"server": ("example.com", 80)},
        ),
        r("scope-no-raw-path", "/users/a%20b", scope={"raw_path": None}),
        r("scope-root-path", "/ping", scope={"root_path": "/prefix"}),
        r("scope-query-unicode", "/search?q=%E2%82%AC&x=a%26b&x=2&empty="),
        r("scope-empty-query-mark", "/search?"),
        r(
            "scope-forwarded",
            "/ping",
            headers=(
                ("x-forwarded-proto", "https"),
                ("x-forwarded-for", "10.0.0.1"),
                ("x-forwarded-host", "public.example"),
            ),
        ),
        # user agents
        r(
            "ua-bot",
            "/ping",
            headers=(("user-agent", "Mozilla/5.0 (compatible; Googlebot/2.1)"),),
            drop_headers=("user-agent",),
        ),
        r(
            "ua-synthetic",
            "/ping",
            headers=(("user-agent", "AlwaysOn"),),
            drop_headers=("user-agent",),
        ),
        r("ua-long", "/ping", headers=(("user-agent", "x" * 400),), drop_headers=("user-agent",)),
        # methods
        r("method-purge", "/ping", "PURGE"),
        r("method-lowercase", "/ping", "get"),
        r("method-trace", "/ping", "TRACE"),
        # propagation
        r("trace-sampled", "/ping", trace="sampled"),
        r("trace-unsampled", "/ping", trace="unsampled"),
        r("trace-state", "/ping", trace="state"),
        r("trace-invalid", "/ping", trace="invalid"),
        r("trace-state-only", "/ping", trace="state-only"),
        # concurrency: three overlapping requests, each with its own trace
        r("conc-a", "/items/1", trace="sampled", group="g1"),
        r("conc-b", "/children", trace="sampled", group="g1"),
        r("conc-c", "/boom", trace="sampled", group="g1"),
        # through httpx.ASGITransport (different scope shape than uvicorn's)
        r("httpx-items", "/items/9?q=z", via="httpx"),
        r("httpx-echo", "/echo", "POST", body=b"hello", via="httpx", trace="state"),
        r("httpx-boom", "/boom", via="httpx"),
        r("httpx-not-found", "/nothing", via="httpx"),
        r("httpx-stream", "/stream", via="httpx"),
        r("httpx-redirect", "/redirect", via="httpx"),
    ]
    return out


def _fastapi_only() -> list[Req]:
    def r(id: str, target: str, method: str = "GET", **kw: Any) -> Req:
        return _r(id, target, method, only=("fastapi",), **kw)

    json = (("content-type", "application/json"),)
    return [
        r("validate-ok", "/validate", "POST", body=b'{"name":"n","qty":2}', headers=json),
        r("validate-bad", "/validate", "POST", body=b'{"name":"n","qty":-1}', headers=json),
        r("validate-malformed", "/validate", "POST", body=b"{nope", headers=json),
        r("validate-no-body", "/validate", "POST"),
        r("put-item", "/items/3", "PUT", body=b'{"name":"n","qty":1}', headers=json),
        r("dep-ok", "/dep/ok", headers=(("x-token", "ok"),)),
        r("dep-unauthorized", "/dep/ok"),
        r("dep-fail", "/dep/fail"),
        r("dep-crash", "/dep/crash"),
        r("background-tasks", "/bg", trace="sampled"),
        r("sync-fastapi", "/sync-fastapi/zed"),
        r("typed-bool", "/typed/true?n=2"),
        r("typed-bool-bad", "/typed/maybe"),
        r("uuid-typed", f"/uuid-typed/{UUID_A}"),
        r("secure-ok", "/api/v1/secure/data", headers=(("x-token", "ok"),)),
        r("secure-denied", "/api/v1/secure/data"),
        r("openapi", "/openapi.json"),
        r("docs", "/docs"),
        r("sub2-item", "/sub2/items/7"),
        r("sub2-boom", "/sub2/boom"),
    ]


def requests_for(app_kind: str) -> list[Req]:
    family = "fastapi" if app_kind.startswith("fastapi") else "starlette"
    reqs = _common() + _fastapi_only()
    out = [q for q in reqs if not q.only or family in q.only]
    if family == "starlette":
        # Starlette serves the same sub-app under /sub only; /api/v1/... exists without routers
        out = [q for q in out if not q.id.startswith(("secure", "sub2"))]
    return out


def big_requests() -> list[Req]:
    r = _r
    return [
        r("big-root", "/"),
        r("big-first", "/big/first"),
        r("big-last", "/big/last", trace="sampled"),
        r("big-m00-root", "/m00/"),
        r("big-m00-param", "/m00/r0/x"),
        r("big-m19-deep", "/m19/r7/12/sub/9"),
        r("big-m38-last-route", "/m38/r14/static-14", trace="sampled"),
        r("big-m38-int", "/m38/r3/5/n"),
        r("big-m38-int-miss", "/m38/r3/abc/n"),
        r("big-wrong-method", "/m10/", "POST"),
        r("big-not-found", "/zzz/yyy"),
        r("big-not-found-near", "/m38/r14/static-15"),
    ] + [r(f"big-sweep-{n:02d}", f"/m{n:02d}/r1/{n}/sub") for n in range(0, 39, 3)]


def cycle_requests() -> list[Req]:
    r = _r
    return [
        r("cyc-ping", "/ping"),
        r("cyc-items", "/items/5", trace="sampled"),
        r("cyc-boom", "/boom"),
        r("cyc-background", "/background"),
    ]


@dataclass(frozen=True)
class Scenario:
    """``instrument``: ``manual`` (instrument_app on the app), ``auto`` (global ``.instrument()``
    before the app exists), ``double`` (instrument_app twice), ``cycle`` (instrument, requests,
    uninstrument_app, requests, instrument again, requests).

    ``kwargs`` are the instrument_app / instrument() keyword arguments by symbolic name:
    ``hooks`` ("ok"|"raising"), ``excluded_urls`` (str), ``capture_request``/``capture_response``/
    ``sanitize`` (lists), ``exclude_spans`` (list), ``explicit_providers`` (bool, default True for
    manual: pass the tracer/meter providers instead of relying on the globals).
    """

    name: str
    app: str
    instrument: str = "manual"
    semconv: str = ""
    env: dict[str, str] = field(default_factory=dict)
    kwargs: dict[str, Any] = field(default_factory=dict)
    requests: str = "default"  # default | big | cycle
    note: str = ""

    @property
    def family(self) -> str:
        return "fastapi" if self.app.startswith("fastapi") else "starlette"


def _sem(mode: str) -> str:
    return {"": "default", "http": "http", "http/dup": "dup"}[mode]


HEADER_ENV = {
    "OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SERVER_REQUEST": (
        "x-custom-request,authorization,cookie,x-secret,content-.*,user-agent"
    ),
    "OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SERVER_RESPONSE": (
        "x-custom-response,x-secret,set-cookie,content-.*,x-multi,x-trace-id,x-probe-span"
    ),
    "OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SANITIZE_FIELDS": (
        "x-secret,authorization,set-cookie,.*cookie.*"
    ),
}


def scenarios() -> list[Scenario]:
    out: list[Scenario] = []
    for mode in SEMCONV_MODES:
        s = _sem(mode)
        for app in ("starlette", "starlette_layered", "fastapi", "fastapi_layered"):
            out.append(Scenario(f"{app}-manual-{s}", app, "manual", mode))
        for app in ("starlette", "fastapi", "fastapi_layered"):
            out.append(Scenario(f"{app}-auto-{s}", app, "auto", mode))
        out.append(
            Scenario(f"fastapi_big-manual-{s}", "fastapi_big", "manual", mode, requests="big")
        )
        out.append(Scenario(f"fastapi_big-auto-{s}", "fastapi_big", "auto", mode, requests="big"))
        out.append(
            Scenario(
                f"fastapi_layered-headers-{s}",
                "fastapi_layered",
                "manual",
                mode,
                env=dict(HEADER_ENV),
                note="header capture + sanitising from the environment",
            )
        )
        out.append(
            Scenario(
                f"starlette_layered-headers-{s}",
                "starlette_layered",
                "manual",
                mode,
                env=dict(HEADER_ENV),
            )
        )
    # configuration matrix on the production-shaped apps (default semconv unless it matters)
    out += [
        Scenario(
            "fastapi_layered-excluded-literal",
            "fastapi_layered",
            env={"OTEL_PYTHON_FASTAPI_EXCLUDED_URLS": "/ping,/children"},
        ),
        Scenario(
            "fastapi_layered-excluded-regex",
            "fastapi_layered",
            env={
                "OTEL_PYTHON_FASTAPI_EXCLUDED_URLS": r".*/items/\d+$,^http://127\.0\.0\.1:8000/static/.*,/ws/.*"
            },
        ),
        Scenario(
            "fastapi_layered-excluded-kwarg",
            "fastapi_layered",
            kwargs={"excluded_urls": "/ping,/uuid/.*"},
        ),
        Scenario(
            "fastapi_layered-excluded-auto",
            "fastapi_layered",
            "auto",
            env={"OTEL_PYTHON_FASTAPI_EXCLUDED_URLS": "/ping,/items/.*"},
        ),
        Scenario(
            "starlette_layered-excluded",
            "starlette_layered",
            env={"OTEL_PYTHON_STARLETTE_EXCLUDED_URLS": "/ping,/items/.*,/static"},
        ),
        Scenario("fastapi_layered-exclude-send", "fastapi_layered", kwargs={"exclude_spans": ["send"]}),
        Scenario(
            "fastapi_layered-exclude-receive", "fastapi_layered", kwargs={"exclude_spans": ["receive"]}
        ),
        Scenario(
            "fastapi_layered-exclude-both",
            "fastapi_layered",
            kwargs={"exclude_spans": ["receive", "send"]},
        ),
        Scenario(
            "fastapi_layered-exclude-both-dup",
            "fastapi_layered",
            semconv="http/dup",
            kwargs={"exclude_spans": ["receive", "send"]},
        ),
        Scenario("fastapi-hooks-ok", "fastapi", kwargs={"hooks": "ok"}),
        Scenario("fastapi-hooks-ok-auto", "fastapi", "auto", kwargs={"hooks": "ok"}),
        Scenario("fastapi-hooks-raising", "fastapi", kwargs={"hooks": "raising"}),
        Scenario("fastapi-hooks-raising-auto", "fastapi", "auto", kwargs={"hooks": "raising"}),
        Scenario("starlette-hooks-ok", "starlette", kwargs={"hooks": "ok"}),
        Scenario("starlette-hooks-raising", "starlette", kwargs={"hooks": "raising"}),
        Scenario("starlette-hooks-ok-auto", "starlette", "auto", kwargs={"hooks": "ok"}),
        Scenario(
            "fastapi_layered-hooks-exclude-send",
            "fastapi_layered",
            kwargs={"hooks": "ok", "exclude_spans": ["send"]},
        ),
        Scenario(
            "fastapi_layered-all-methods",
            "fastapi_layered",
            env={"OTEL_PYTHON_INSTRUMENTATION_HTTP_CAPTURE_ALL_METHODS": "true"},
        ),
        Scenario(
            "fastapi_layered-all-methods-http",
            "fastapi_layered",
            "manual",
            "http",
            env={"OTEL_PYTHON_INSTRUMENTATION_HTTP_CAPTURE_ALL_METHODS": "true"},
        ),
        Scenario(
            "fastapi_layered-headers-kwargs",
            "fastapi_layered",
            kwargs={
                "capture_request": ["x-custom-request", "authorization", "x-forwarded-.*"],
                "capture_response": ["x-custom-response", "set-cookie", "x-trace-id"],
                "sanitize": ["authorization", "set-cookie"],
            },
        ),
        Scenario(
            "fastapi_layered-headers-all",
            "fastapi_layered",
            env={
                "OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SERVER_REQUEST": "all",
                "OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SERVER_RESPONSE": "all",
            },
        ),
        Scenario(
            "fastapi_layered-sampler-off",
            "fastapi_layered",
            env={"OTEL_TRACES_SAMPLER": "always_off"},
            note="no spans, metrics unchanged",
        ),
        Scenario(
            "fastapi_layered-sampler-parent-off",
            "fastapi_layered",
            env={"OTEL_TRACES_SAMPLER": "parentbased_always_off"},
        ),
        Scenario(
            "fastapi_layered-global-providers", "fastapi_layered", kwargs={"explicit_providers": False}
        ),
        Scenario("fastapi-double-instrument", "fastapi", "double"),
        Scenario("starlette-double-instrument", "starlette", "double"),
        Scenario("fastapi_layered-cycle", "fastapi_layered", "cycle", requests="cycle"),
        Scenario("starlette_layered-cycle", "starlette_layered", "cycle", requests="cycle"),
    ]
    return out


SCENARIOS: dict[str, Scenario] = {s.name: s for s in scenarios()}
assert len(SCENARIOS) == len(scenarios()), "duplicate scenario names"


def scenario_requests(scn: Scenario) -> list[Req]:
    if scn.requests == "big":
        return big_requests()
    if scn.requests == "cycle":
        return cycle_requests()
    return requests_for(scn.app)


# --------------------------------------------------------------------------- real uvicorn variant


@dataclass(frozen=True)
class ServerScenario:
    name: str
    app: str
    uvicorn_args: tuple[str, ...] = ("--http", "h11", "--loop", "asyncio")
    env: dict[str, str] = field(default_factory=dict)


SERVER_SCENARIOS: dict[str, ServerScenario] = {
    s.name: s
    for s in (
        ServerScenario("uvicorn-fastapi_layered-h11", "fastapi_layered"),
        ServerScenario(
            "uvicorn-fastapi_layered-httptools",
            "fastapi_layered",
            ("--http", "httptools", "--loop", "uvloop"),
        ),
        ServerScenario("uvicorn-starlette_layered-h11", "starlette_layered"),
        ServerScenario("uvicorn-fastapi-headers", "fastapi", env=dict(HEADER_ENV)),
    )
}

# (method, target, headers, body); every request gets a traceparent carrying its ordinal
SERVER_REQUESTS: tuple[tuple[str, str, dict[str, str], bytes | None], ...] = (
    ("GET", "/ping", {}, None),
    ("GET", "/items/42?q=hello%20world&limit=5", {}, None),
    ("GET", "/nothing", {}, None),
    ("GET", "/boom", {}, None),
    ("GET", "/http-error", {}, None),
    ("GET", "/children", {"baggage": BAGGAGE}, None),
    ("GET", "/stream", {}, None),
    ("GET", "/redirect", {}, None),
    ("GET", "/slash", {}, None),
    ("GET", "/static/hello.txt", {}, None),
    ("GET", "/background", {}, None),
    (
        "GET",
        "/headers",
        {"x-custom-request": "a", "x-secret": "hunter2", "authorization": "Bearer abc"},
        None,
    ),
    ("POST", "/echo", {"content-type": "application/json"}, b'{"a":1}'),
    ("HEAD", "/ping", {}, None),
    (
        "OPTIONS",
        "/ping",
        {"origin": "https://app.example", "access-control-request-method": "GET"},
        None,
    ),
    ("GET", "/sub/items/7", {}, None),
    ("GET", "/raw/trailers", {}, None),
    ("GET", "/api/v1/tagged/orders/" + UUID_A, {}, None),
    ("WS", "/ws/echo", {}, b"hello"),
)
