"""Tests of the rustotel Python bindings: the GIL during synchronous export and the garbage
collector's view of native objects (not ported from upstream)."""

import contextlib
import gc
import socket
import threading
import time
import weakref

import pytest
from opentelemetry.sdk.trace.export import SimpleSpanProcessor as StockSimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

import rustotel
from rustotel import export


@contextlib.contextmanager
def silent_collector():
    """A TCP server that accepts connections and never answers."""
    server = socket.socket()
    server.bind(("127.0.0.1", 0))
    server.listen(8)
    accepted = []

    def accept_forever():
        while True:
            try:
                accepted.append(server.accept()[0])
            except OSError:
                return

    threading.Thread(target=accept_forever, daemon=True).start()
    try:
        yield f"http://127.0.0.1:{server.getsockname()[1]}/v1/traces"
    finally:
        server.close()
        for conn in accepted:
            conn.close()


class Ticker:
    """A pure-Python thread that records the longest gap between two of its iterations."""

    def __init__(self):
        self.max_gap = 0.0
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)

    def _run(self):
        last = time.monotonic()
        while not self._stop.wait(0.005):
            now = time.monotonic()
            self.max_gap = max(self.max_gap, now - last)
            last = now

    def __enter__(self):
        self._thread.start()
        return self

    def __exit__(self, *exc):
        self._stop.set()
        self._thread.join()


@pytest.fixture
def blocking_provider():
    with silent_collector() as endpoint:
        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        provider.add_span_processor(
            export.SimpleSpanProcessor(export.OTLPSpanExporter(endpoint=endpoint, timeout=1.0))
        )
        yield provider
        provider.shutdown()


def test_native_simple_processor_exports_without_the_gil(blocking_provider):
    span = blocking_provider.get_tracer("t").start_span("s")

    with Ticker() as ticker:
        started = time.monotonic()
        span.end()
        took = time.monotonic() - started

    assert took > 0.5, "the export must block on the silent collector for the test to mean anything"
    assert ticker.max_gap < 0.25


def test_span_is_usable_from_other_threads_while_end_exports(blocking_provider):
    span = blocking_provider.get_tracer("t").start_span("s")
    ender = threading.Thread(target=span.end)
    started = time.monotonic()
    ender.start()
    time.sleep(0.2)  # the ending thread is now inside the blocking export

    span.set_attribute("late", 1)
    observed = (span.is_recording(), span.end_time is not None, span.name)
    waited = time.monotonic() - started
    ender.join()

    assert observed == (False, True, "s")
    assert waited < 0.5, "the other thread had to wait for the export to finish"


def test_python_processors_still_see_the_ended_span_with_a_native_simple_processor(
    blocking_provider,
):
    seen = []

    class Processor:
        def on_start(self, span, parent_context=None):
            seen.append(("start", span.is_recording()))

        def _on_ending(self, span):
            seen.append(("ending", span.is_recording()))

        def on_end(self, span):
            seen.append(("end", span.end_time is not None))

        def shutdown(self):
            pass

        def force_flush(self, timeout_millis=30000):
            return True

    blocking_provider.add_span_processor(Processor())
    blocking_provider.get_tracer("t").start_span("s").end()

    assert seen == [("start", True), ("ending", True), ("end", True)]


class _CyclicProcessor(StockSimpleSpanProcessor):
    """A processor that refers back to the provider it is registered on."""

    def __init__(self, provider, exporter):
        super().__init__(exporter)
        self.provider = provider


def test_provider_processor_cycle_is_collected():
    provider = rustotel.TracerProvider(shutdown_on_exit=False)
    provider.add_span_processor(_CyclicProcessor(provider, InMemorySpanExporter()))
    provider_ref = weakref.ref(provider)

    del provider
    gc.collect()

    assert provider_ref() is None


def test_finished_span_held_by_its_processor_is_collected():
    exporter = InMemorySpanExporter()
    provider = rustotel.TracerProvider(shutdown_on_exit=False)
    provider.add_span_processor(StockSimpleSpanProcessor(exporter))
    span = provider.get_tracer("t").start_span("s")
    span.end()
    assert exporter.get_finished_spans() == (span,)
    span_ref = weakref.ref(span)

    del span, exporter, provider
    gc.collect()

    assert span_ref() is None


def test_tracer_and_scope_held_by_a_processor_are_collected():
    class Holder(StockSimpleSpanProcessor):
        def __init__(self, scope):
            super().__init__(InMemorySpanExporter())
            self.scope = scope

    provider = rustotel.TracerProvider(shutdown_on_exit=False)
    tracer = provider.get_tracer("t")
    holder = Holder(tracer.start_as_current_span("s"))
    provider.add_span_processor(holder)
    holder_ref = weakref.ref(holder)

    del tracer, provider, holder
    gc.collect()

    assert holder_ref() is None
