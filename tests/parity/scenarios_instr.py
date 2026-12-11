# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Real instrumentations that run offline (httpx/requests/urllib against a local server, sqlalchemy+sqlite,
sqlite3, redis via fakeredis). Same contract as scenarios.py: ``fn(provider)``, run once per SDK."""
from __future__ import annotations

import asyncio
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from opentelemetry import trace
from opentelemetry.trace import SpanKind
from scenarios import INSTR, scenario


def instr(name=None, **kw):
    return scenario(name, registry=INSTR, **kw)


class _H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        if self.path.startswith("/fail"):
            body, code = b"nope", 503
        else:
            body, code = b"hello", 200
        self.send_response(code)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Content-Type", "text/plain")
        self.end_headers()
        self.wfile.write(body)

    do_POST = do_GET

    def log_message(self, *a):
        pass


class LocalServer:
    def __enter__(self):
        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), _H)
        self.t = threading.Thread(target=self.srv.serve_forever, daemon=True)
        self.t.start()
        self.url = f"http://127.0.0.1:{self.srv.server_address[1]}"
        return self

    def __exit__(self, *a):
        self.srv.shutdown()
        self.srv.server_close()


@instr(expect_spans=6)
def sc_httpx_client(provider):
    from opentelemetry.instrumentation.httpx import HTTPXClientInstrumentor
    import httpx

    HTTPXClientInstrumentor().instrument(tracer_provider=provider)
    try:
        with LocalServer() as srv:
            tracer = provider.get_tracer("app")
            with tracer.start_as_current_span("outer", kind=SpanKind.SERVER):
                with httpx.Client() as c:
                    c.get(srv.url + "/ok?x=1")
                    c.get(srv.url + "/fail")
                    c.post(srv.url + "/post", content=b"abc")

                async def go():
                    async with httpx.AsyncClient() as ac:
                        await ac.get(srv.url + "/async")

                asyncio.run(go())
            try:
                httpx.get("http://127.0.0.1:1/refused", timeout=1)
            except httpx.HTTPError:
                pass
    finally:
        HTTPXClientInstrumentor().uninstrument()


@instr(expect_spans=3)
def sc_requests_urllib(provider):
    from opentelemetry.instrumentation.requests import RequestsInstrumentor
    from opentelemetry.instrumentation.urllib import URLLibInstrumentor
    import requests
    import urllib.request

    RequestsInstrumentor().instrument(tracer_provider=provider)
    URLLibInstrumentor().instrument(tracer_provider=provider)
    try:
        with LocalServer() as srv:
            requests.get(srv.url + "/r?a=b")
            requests.get(srv.url + "/fail")
            urllib.request.urlopen(srv.url + "/u").read()
    finally:
        RequestsInstrumentor().uninstrument()
        URLLibInstrumentor().uninstrument()


@instr(expect_spans=None)
def sc_sqlalchemy_sqlite(provider):
    from opentelemetry.instrumentation.sqlalchemy import SQLAlchemyInstrumentor
    import sqlalchemy as sa

    engine = sa.create_engine("sqlite://")
    SQLAlchemyInstrumentor().instrument(engine=engine, tracer_provider=provider)
    try:
        with engine.begin() as conn:
            conn.execute(sa.text("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)"))
            conn.execute(sa.text("INSERT INTO t (name) VALUES (:n)"), {"n": "a"})
            conn.execute(sa.text("INSERT INTO t (name) VALUES (:n)"), [{"n": "b"}, {"n": "c"}])
            rows = conn.execute(sa.text("SELECT * FROM t WHERE id > :i"), {"i": 0}).fetchall()
        tracer = provider.get_tracer("app")
        with tracer.start_as_current_span("parent"):
            with engine.connect() as conn:
                conn.execute(sa.text("SELECT count(*) FROM t")).scalar()
                try:
                    conn.execute(sa.text("SELECT * FROM missing_table"))
                except sa.exc.OperationalError:
                    pass
        return {"rows": len(rows)}
    finally:
        SQLAlchemyInstrumentor().uninstrument()


@instr(expect_spans=None)
def sc_sqlite3_dbapi(provider):
    from opentelemetry.instrumentation.sqlite3 import SQLite3Instrumentor
    import sqlite3

    SQLite3Instrumentor().instrument(tracer_provider=provider)
    try:
        conn = sqlite3.connect(":memory:")
        cur = conn.cursor()
        cur.execute("CREATE TABLE t (a)")
        cur.execute("INSERT INTO t VALUES (?)", (1,))
        cur.execute("SELECT a FROM t")
        cur.fetchall()
        try:
            cur.execute("SELECT * FROM nope")
        except sqlite3.OperationalError:
            pass
        conn.close()
    finally:
        SQLite3Instrumentor().uninstrument()


@instr(expect_spans=None)
def sc_redis_fakeredis(provider):
    from opentelemetry.instrumentation.redis import RedisInstrumentor
    import fakeredis

    RedisInstrumentor().instrument(tracer_provider=provider)
    try:
        r = fakeredis.FakeRedis(host="fake-redis", port=6379)
        r.set("k", "v")
        r.get("k")
        r.hset("h", mapping={"a": "1"})
        pipe = r.pipeline()
        pipe.set("p1", "1")
        pipe.get("p1")
        pipe.execute()
        try:
            r.execute_command("NOSUCHCOMMAND")
        except Exception:  # noqa: BLE001
            pass
        tracer = provider.get_tracer("app")
        with tracer.start_as_current_span("parent"):
            r.incr("counter")
    finally:
        RedisInstrumentor().uninstrument()


@instr(expect_spans=None)
def sc_asgi_starlette_testclient(provider):
    """Starlette app (no uvicorn) through the real asgi/starlette instrumentation using TestClient in-process."""
    from opentelemetry.instrumentation.starlette import StarletteInstrumentor
    from starlette.applications import Starlette
    from starlette.responses import JSONResponse, PlainTextResponse
    from starlette.routing import Route
    from starlette.testclient import TestClient

    async def item(request):
        trace.get_current_span().set_attribute("enduser.id", "u-1")
        with provider.get_tracer("app").start_as_current_span("work", kind=SpanKind.INTERNAL):
            pass
        return JSONResponse({"id": request.path_params["id"]})

    async def boom(request):
        raise RuntimeError("kaboom")

    app = Starlette(routes=[Route("/items/{id}", item), Route("/boom", boom), Route("/p", lambda r: PlainTextResponse("ok"))])
    StarletteInstrumentor().instrument_app(app, tracer_provider=provider)
    try:
        client = TestClient(app, raise_server_exceptions=False)
        client.get("/items/42?q=1", headers={"traceparent": "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01", "tracestate": "a=1", "user-agent": "parity/1"})
        client.get("/boom", headers={"user-agent": "parity/1"})
        client.get("/missing", headers={"user-agent": "parity/1"})
        client.get("/p", headers={"user-agent": "parity/1"})
    finally:
        StarletteInstrumentor().uninstrument_app(app)
