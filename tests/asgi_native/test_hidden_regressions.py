# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Regressions found by an external battery: ours must export what the stock instrumentation
exports when routes change under a running app, when the ASGI scope holds container subclasses and
when span limits are set."""

import asyncio

import fastapi
import pytest
from fastapi.routing import APIRoute
from opentelemetry.instrumentation.fastapi import FastAPIInstrumentor as StockInstrumentor
from opentelemetry.instrumentation.asgi import OpenTelemetryMiddleware as StockMiddleware
from opentelemetry.sdk.trace import SpanLimits, TracerProvider as StockProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

import rustotel
from rustotel.export import SimpleSpanProcessor as RustSimpleSpanProcessor
from rustotel.instrumentation.asgi import OpenTelemetryMiddleware as OwnMiddleware
from rustotel.instrumentation.fastapi import FastAPIInstrumentor as OwnInstrumentor


def providers(**kwargs):
    """(stock provider, exporter), (rustotel provider, exporter)."""
    stock_exporter, own_exporter = InMemorySpanExporter(), InMemorySpanExporter()
    stock = StockProvider(**kwargs)
    stock.add_span_processor(SimpleSpanProcessor(stock_exporter))
    own = rustotel.TracerProvider(**kwargs)
    own.add_span_processor(RustSimpleSpanProcessor(own_exporter))
    return (stock, stock_exporter), (own, own_exporter)


def summary(exporter):
    out = []
    for span in exporter.get_finished_spans():
        out.append(
            (
                span.name,
                span.kind.name,
                span.status.status_code.name,
                dict(span.attributes),
                span.dropped_attributes,
                [(e.name, e.dropped_attributes) for e in span.events],
            )
        )
    return out


async def call(app, path, scope_factory=None, method="GET"):
    scope = {
        "type": "http", "asgi": {"version": "3.0"}, "http_version": "1.1", "method": method,
        "path": path, "raw_path": path.encode(), "query_string": b"a=1", "root_path": "",
        "scheme": "http", "client": ("127.0.0.1", 5000), "server": ("127.0.0.1", 8000),
        "headers": [(b"host", b"example.com"), (b"user-agent", b"t"), (b"accept", b"*/*")],
    }
    if scope_factory:
        scope = scope_factory(scope)

    async def receive():
        return {"type": "http.request", "body": b"", "more_body": False}

    async def send(_message):
        return None

    await app(scope, receive, send)


def build_app():
    app = fastapi.FastAPI()

    @app.get("/orders/{order_id}")
    async def order(order_id: int):
        return {"id": order_id}

    @app.get("/other")
    async def other():
        return {}

    return app


def run_both(setup, requests, **provider_kwargs):
    results = []
    for instrumentor, (provider, exporter) in zip(
        (StockInstrumentor, OwnInstrumentor), providers(**provider_kwargs)
    ):
        app = build_app()
        instrumentor.instrument_app(app, tracer_provider=provider)
        try:
            asyncio.run(requests(app, setup))
        finally:
            instrumentor.uninstrument_app(app)
        results.append(summary(exporter))
    return results


def test_a_replaced_route_is_named_after_the_replacement():
    async def requests(app, _setup):
        await call(app, "/other")
        routes = app.router.routes
        await call(app, "/orders/1")
        index = next(i for i, r in enumerate(routes) if getattr(r, "path", "") == "/orders/{order_id}")
        assert 0 < index < len(routes) - 1

        async def endpoint(n: int):
            return {"n": n}

        routes[index] = APIRoute("/n2/{n:int}", endpoint, methods=["GET"])
        await call(app, "/n2/5")

    stock, ours = run_both(None, requests)
    assert any(name == "GET /n2/{n:int}" for name, *_ in stock)
    assert ours == stock


class Dict(dict):
    pass


class List(list):
    pass


class Tuple(tuple):
    pass


def subclassed(scope):
    scope = Dict(scope)
    scope["headers"] = List(Tuple(pair) for pair in scope["headers"])
    scope["client"] = Tuple(scope["client"])
    scope["server"] = List(scope["server"])
    scope["asgi"] = Dict(scope["asgi"])
    return scope


def test_container_subclasses_in_the_scope_export_the_stock_spans():
    async def requests(app, _setup):
        await call(app, "/orders/7", subclassed)

    stock, ours = run_both(None, requests)
    assert [s[0] for s in stock].count("GET /orders/{order_id} http send") == 2
    assert ours == stock


def test_container_subclasses_in_the_messages_export_the_stock_spans():
    async def requests(app, _setup):
        outer = app

        async def wrapper(scope, receive, send):
            async def send_subclass(message):
                message = Dict(message)
                if "headers" in message:
                    message["headers"] = List(Tuple(pair) for pair in message["headers"])
                await send(message)

            await outer(scope, receive, send_subclass)

        await call(wrapper, "/orders/7", subclassed)

    stock, ours = run_both(None, requests)
    assert ours == stock


@pytest.mark.parametrize("limit", [1, 2, 3, 5, 8, 12, 16, 20])
def test_span_attribute_limit_counts_every_dropped_set(limit):
    async def requests(app, _setup):
        await call(app, "/orders/7")
        await call(app, "/nothing")

    stock, ours = run_both(None, requests, span_limits=SpanLimits(max_span_attributes=limit))
    assert ours == stock


def test_event_limit_matches():
    def boom_app():
        app = fastapi.FastAPI()

        @app.get("/boom")
        async def boom():
            raise RuntimeError("x")

        return app

    results = []
    for instrumentor, (provider, exporter) in zip(
        (StockInstrumentor, OwnInstrumentor),
        providers(span_limits=SpanLimits(max_events=0, max_event_attributes=1)),
    ):
        app = boom_app()
        instrumentor.instrument_app(app, tracer_provider=provider)
        with pytest.raises(RuntimeError):
            asyncio.run(call(app, "/boom"))
        instrumentor.uninstrument_app(app)
        results.append(summary(exporter))
    assert results[0] == results[1]


def test_a_mapping_scope_that_is_not_a_dict_is_served_by_the_stock_code():
    from collections import UserDict

    async def requests(app, _setup):
        await call(app, "/orders/7", lambda scope: UserDict(scope))

    stock, ours = run_both(None, requests)
    assert [s[0] for s in stock].count("GET /orders/{order_id} http send") == 2
    assert ours == stock


def test_a_dict_subclass_scope_with_overridden_lookups_behaves_like_stock():
    class Shouting(dict):
        def get(self, key, default=None):
            value = super().get(key, default)
            return value.upper() if key == "method" and isinstance(value, str) else value

        def __getitem__(self, key):
            value = super().__getitem__(key)
            return value.upper() if key == "method" and isinstance(value, str) else value

    async def requests(app, _setup):
        await call(app, "/orders/7", lambda scope: Shouting(scope))

    stock, ours = run_both(None, requests)
    assert ours == stock


def test_messages_that_are_mappings_but_not_dicts_get_the_stock_spans():
    from collections import UserDict

    async def requests(app, _setup):
        async def wrapper(scope, receive, send):
            async def send_userdict(message):
                await send(message)

            await app(scope, receive, send_userdict)

        await call(wrapper, "/orders/7")

    stock, ours = run_both(None, requests)
    assert ours == stock
