"""rustotel.asgi.FlushOnShutdown protocol behaviour (the uvicorn end to end run is tests/parity/test_flush_on_shutdown.py)."""

import asyncio

import pytest
from opentelemetry import trace as trace_api
from opentelemetry.sdk.trace import TracerProvider as StockTracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

import rustotel
from rustotel.asgi import FlushOnShutdown, flush_on_shutdown


def _batch_provider(kind):
    exporter = InMemorySpanExporter()
    provider = rustotel.TracerProvider(shutdown_on_exit=False) if kind == "rustotel" else StockTracerProvider(shutdown_on_exit=False)
    provider.add_span_processor(BatchSpanProcessor(exporter, schedule_delay_millis=60_000))
    return provider, exporter


async def _lifespan(app):
    """Drive the lifespan protocol like a server; returns the list of messages the app sent, in order."""
    inbox, sent = [{"type": "lifespan.startup"}, {"type": "lifespan.shutdown"}], []

    async def receive():
        return inbox.pop(0)

    async def send(message):
        sent.append(message["type"])

    await app({"type": "lifespan"}, receive, send)
    return sent


def _lifespan_app(shutdown_type="lifespan.shutdown.complete", on_shutdown=lambda: None):
    async def app(scope, receive, send):
        assert (await receive())["type"] == "lifespan.startup"
        await send({"type": "lifespan.startup.complete"})
        assert (await receive())["type"] == "lifespan.shutdown"
        on_shutdown()
        await send({"type": shutdown_type})

    return app


@pytest.mark.parametrize("kind", ["rustotel", "stock"])
def test_flushes_the_global_provider_before_shutdown_completes(kind, monkeypatch):
    provider, exporter = _batch_provider(kind)
    monkeypatch.setattr(trace_api, "get_tracer_provider", lambda: provider)
    tracer = provider.get_tracer("t")
    seen_at_complete = []

    def in_shutdown_handler():
        with tracer.start_as_current_span("from-shutdown-handler"):
            pass

    app = flush_on_shutdown(_lifespan_app(on_shutdown=in_shutdown_handler))
    with tracer.start_as_current_span("request"):
        pass
    assert exporter.get_finished_spans() == ()  # 60 s delay: still queued

    async def run():
        inbox, sent = [{"type": "lifespan.startup"}, {"type": "lifespan.shutdown"}], []

        async def receive():
            return inbox.pop(0)

        async def send(message):
            sent.append(message["type"])
            if message["type"] == "lifespan.shutdown.complete":
                seen_at_complete.extend(s.name for s in exporter.get_finished_spans())

        await app({"type": "lifespan"}, receive, send)
        return sent

    assert asyncio.run(run()) == ["lifespan.startup.complete", "lifespan.shutdown.complete"]
    assert sorted(seen_at_complete) == ["from-shutdown-handler", "request"]  # exported before the server was told
    provider.shutdown()


def test_shutdown_failed_also_flushes(monkeypatch):
    provider, exporter = _batch_provider("rustotel")
    monkeypatch.setattr(trace_api, "get_tracer_provider", lambda: provider)
    with provider.get_tracer("t").start_as_current_span("s"):
        pass
    assert asyncio.run(_lifespan(FlushOnShutdown(_lifespan_app("lifespan.shutdown.failed")))) == ["lifespan.startup.complete", "lifespan.shutdown.failed"]
    assert [s.name for s in exporter.get_finished_spans()] == ["s"]
    provider.shutdown()


def test_never_raises_and_still_completes(monkeypatch):
    class Boom:
        def force_flush(self, timeout_millis):
            raise RuntimeError("exporter exploded")

    monkeypatch.setattr(trace_api, "get_tracer_provider", lambda: Boom())
    assert asyncio.run(_lifespan(flush_on_shutdown(_lifespan_app()))) == ["lifespan.startup.complete", "lifespan.shutdown.complete"]


def test_provider_without_force_flush_is_fine(monkeypatch):
    monkeypatch.setattr(trace_api, "get_tracer_provider", lambda: trace_api.ProxyTracerProvider())
    assert asyncio.run(_lifespan(flush_on_shutdown(_lifespan_app()))) == ["lifespan.startup.complete", "lifespan.shutdown.complete"]


def test_timeout_is_passed_to_force_flush(monkeypatch):
    calls = []

    class P:
        def force_flush(self, timeout_millis):
            calls.append(timeout_millis)
            return True

    monkeypatch.setattr(trace_api, "get_tracer_provider", lambda: P())
    asyncio.run(_lifespan(flush_on_shutdown(_lifespan_app(), timeout_millis=1234)))
    assert calls == [1234]


def test_http_and_websocket_scopes_pass_through_without_flushing(monkeypatch):
    class P:
        def force_flush(self, timeout_millis):
            raise AssertionError("must not flush on a request")

    monkeypatch.setattr(trace_api, "get_tracer_provider", lambda: P())
    seen = []

    async def inner(scope, receive, send):
        seen.append((scope["type"], receive, send))

    app = flush_on_shutdown(inner)
    marker = object()
    for kind in ("http", "websocket"):
        asyncio.run(app({"type": kind}, marker, marker))
    assert seen == [("http", marker, marker), ("websocket", marker, marker)]
