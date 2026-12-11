# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Small FastAPI app used by the FastAPI parity test and by bench/http_bench.py (instrumentation is applied from outside)."""
from __future__ import annotations

import asyncio
import os

from fastapi import FastAPI, HTTPException, Request
from opentelemetry import baggage, trace


def build_app(n_children: int = 3) -> FastAPI:
    app = FastAPI()
    tracer = trace.get_tracer("parity.app", "0.1")

    @app.get("/ping")
    async def ping():
        return {"ok": True}

    @app.get("/provider")
    async def provider():
        return {"module": type(trace.get_tracer_provider()).__module__.split(".")[0]}

    @app.get("/items/{item_id}")
    async def item(item_id: int, q: str | None = None, limit: int = 10):
        server_span = trace.get_current_span()
        server_span.set_attribute("enduser.id", "user-42")  # through the API, on the server span
        server_span.set_attribute("item.id", item_id)
        with tracer.start_as_current_span("db.query", kind=trace.SpanKind.CLIENT, attributes={"db.system": "sqlite", "db.statement": "SELECT 1"}) as s:
            s.add_event("row", {"n": 1})
            await asyncio.sleep(0)
            with tracer.start_as_current_span("db.fetch"):
                pass
        with tracer.start_as_current_span("render") as r:
            r.set_attribute("q", q or "")
        return {"item_id": item_id, "q": q, "limit": limit}

    @app.get("/sync/{name}")
    def sync_route(name: str):
        # runs in the starlette threadpool: the context must travel with copy_context
        with tracer.start_as_current_span("sync.work", attributes={"name": name}):
            trace.get_current_span().set_attribute("thread", "pool")
        return {"name": name}

    @app.get("/boom")
    async def boom():
        with tracer.start_as_current_span("about-to-fail"):
            pass
        raise RuntimeError("kaboom")

    @app.get("/http-error")
    async def http_error():
        raise HTTPException(status_code=418, detail="teapot")

    @app.post("/echo")
    async def echo(request: Request):
        body = await request.body()
        return {"len": len(body), "baggage": dict(baggage.get_all())}

    @app.get("/n/{count}")
    async def children(count: int):
        for i in range(count):
            with tracer.start_as_current_span(f"child-{i}") as s:
                s.set_attribute("i", i)
        return {"n": count}

    @app.get("/bench")
    async def bench():
        for i in range(n_children):
            with tracer.start_as_current_span("child") as s:
                s.set_attribute("i", i)
                s.set_attribute("kind", "bench")
        return {"ok": True}

    return app


app = build_app(int(os.environ.get("BENCH_CHILDREN", "3")))
