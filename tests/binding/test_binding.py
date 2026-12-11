# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Tests of the rustotel Python bindings themselves (not ported from upstream)."""

import asyncio
import gc
import logging
import os
import subprocess
import sys

import pytest
from opentelemetry import context as context_api
from opentelemetry import trace
from opentelemetry.sdk.trace import SpanProcessor
from opentelemetry.sdk.trace import sampling
from opentelemetry.sdk.trace.id_generator import IdGenerator
from opentelemetry.trace import SpanKind, Status, StatusCode
from opentelemetry.trace.propagation.tracecontext import TraceContextTextMapPropagator

import rustotel
from rustotel import _native


def test_import_and_virtual_subclasses(tracer):
    span = tracer.start_span("s")
    assert isinstance(span, trace.Span)
    assert isinstance(tracer, trace.Tracer)
    assert isinstance(rustotel.TracerProvider(shutdown_on_exit=False), trace.TracerProvider)
    span.end()


def test_nested_sync_async_and_decorator(tracer, exporter):
    @tracer.start_as_current_span("sync")
    def f():
        return trace.get_current_span().name

    @tracer.start_as_current_span("async")
    async def g():
        await asyncio.sleep(0)
        return trace.get_current_span().name

    assert f() == "sync"
    assert f() == "sync"
    assert asyncio.run(g()) == "async"
    names = [s.name for s in exporter.get_finished_spans()]
    assert names == ["sync", "sync", "async"]
    assert not trace.get_current_span().get_span_context().is_valid


def test_span_scope_is_single_use(tracer):
    cm = tracer.start_as_current_span("x")
    with cm:
        pass
    with pytest.raises(RuntimeError):
        with cm:
            pass


def test_exception_recorded_by_use_span_semantics(tracer, exporter):
    with pytest.raises(ValueError):
        with tracer.start_as_current_span("e"):
            raise ValueError("boom")
    (span,) = exporter.get_finished_spans()
    assert span.status.status_code is StatusCode.ERROR
    assert span.status.description == "ValueError: boom"
    (event,) = span.events
    assert event.name == "exception"
    assert event.attributes["exception.type"] == "ValueError"
    assert event.attributes["exception.escaped"] == "False"
    assert "Traceback" in event.attributes["exception.stacktrace"]


def test_base_exception_is_not_recorded(tracer, exporter):
    with pytest.raises(KeyboardInterrupt):
        with tracer.start_as_current_span("k"):
            raise KeyboardInterrupt
    (span,) = exporter.get_finished_spans()
    assert span.status.status_code is StatusCode.UNSET
    assert span.events == ()


def test_span_context_manager_marks_escaped(tracer, exporter):
    with pytest.raises(KeyError):
        with tracer.start_span("e") as span:
            raise KeyError("k")
    (done,) = exporter.get_finished_spans()
    assert done.events[0].attributes["exception.escaped"] == "True"
    assert done.status.description.startswith("KeyError")
    assert not span.is_recording()


def test_w3c_round_trip(tracer):
    prop = TraceContextTextMapPropagator()
    with tracer.start_as_current_span("a"):
        carrier = {}
        prop.inject(carrier)
    assert carrier["traceparent"].endswith("-03")
    ctx = prop.extract(carrier)
    with tracer.start_as_current_span("b", context=ctx) as span:
        parent = span.parent
        assert parent.is_remote
        assert span.get_span_context().trace_id == parent.trace_id


def test_parent_from_foreign_span(tracer):
    sc = trace.SpanContext(5, 6, True, trace.TraceFlags(1))
    ctx = trace.set_span_in_context(trace.NonRecordingSpan(sc))
    span = tracer.start_span("c", context=ctx)
    assert span.parent == sc
    assert span.get_span_context().trace_id == 5


def test_bad_span_context_type_raises(tracer):
    class Weird(trace.NonRecordingSpan):
        def get_span_context(self):
            return "nope"

    ctx = trace.set_span_in_context(Weird(trace.INVALID_SPAN_CONTEXT))
    with pytest.raises(TypeError, match="parent_span_context must be a SpanContext or None."):
        tracer.start_span("c", context=ctx)


def test_attribute_conversion(tracer, exporter, caplog):
    class S(str):
        pass

    with caplog.at_level(logging.WARNING):
        with tracer.start_as_current_span(
            "a",
            attributes={
                "s": "x\ud800y",
                "i": 1,
                "f": 1.5,
                "b": True,
                "by": b"raw",
                "seq": [1, 2],
                "sub": S("ok"),
                "subseq": [S("a")],
                "big": 2**70,
                "none": None,
                "dict": {},
                "mixed": [1, "a"],
                "withnone": [1, None],
            },
        ):
            pass
    (span,) = exporter.get_finished_spans()
    a = dict(span.attributes)
    assert a["s"] == "x\ufffdy"
    assert a["by"] == b"raw" and a["seq"] == (1, 2) and a["sub"] == "ok"
    assert a["withnone"] == (1, None)
    assert a["big"] == 2**70  # kept like stock (only the OTLP encoder rejects it)
    assert a["subseq"] == ("a",) and a["none"] is None and a["dict"] == {}
    assert a["mixed"] == (1, "a")
    assert not caplog.records


def test_non_dict_mapping_attributes(tracer, exporter):
    from types import MappingProxyType

    with tracer.start_as_current_span("m", attributes=MappingProxyType({"a": 1})) as s:
        s.set_attributes(MappingProxyType({"b": 2}))
    assert dict(exporter.get_finished_spans()[0].attributes) == {"a": 1, "b": 2}


def test_read_api(tracer, exporter):
    link_ctx = trace.SpanContext(9, 9, False)
    with tracer.start_as_current_span("r", kind=SpanKind.CLIENT, links=[trace.Link(link_ctx, {"k": "v"})]) as s:
        s.add_event("e", {"a": 1}, timestamp=5)
        assert s.name == "r" and s.kind is SpanKind.CLIENT
        assert s.is_recording() and s.end_time is None
        assert s.instrumentation_scope.name == "t"
        assert s.resource.attributes["service.name"]
        assert s.events[0].timestamp == 5
        assert s.links[0].context == link_ctx and dict(s.links[0].attributes) == {"k": "v"}
        assert isinstance(s.status, Status)
        assert "Span(name=" in repr(s)
        assert '"name": "r"' in s.to_json()
    assert not s.is_recording() and s.end_time >= s.start_time


def test_set_status_rules(tracer, exporter, caplog):
    s = tracer.start_span("s")
    s.set_status(StatusCode.UNSET)
    assert s.status.status_code is StatusCode.UNSET
    s.set_status(StatusCode.ERROR, "bad")
    assert s.status.description == "bad"
    s.set_status(Status(StatusCode.OK))
    s.set_status(StatusCode.ERROR, "again")
    assert s.status.status_code is StatusCode.OK
    s.end()


def test_unsampled_is_non_recording(exporter):
    p = rustotel.TracerProvider(sampler=sampling.ALWAYS_OFF, shutdown_on_exit=False)
    t = p.get_tracer("t")
    s = t.start_span("x")
    assert isinstance(s, trace.NonRecordingSpan) and not s.is_recording()
    assert s.get_span_context().trace_flags == 0x02
    child = t.start_span("y", context=trace.set_span_in_context(s))
    assert child.get_span_context().trace_id == s.get_span_context().trace_id
    p.shutdown()


class Custom(sampling.Sampler):
    def __init__(self):
        self.calls = []

    def should_sample(self, parent_context, trace_id, name, kind=None, attributes=None, links=None, trace_state=None):
        self.calls.append((parent_context, trace_id, name, kind, attributes, links))
        keep = name != "drop"
        return sampling.SamplingResult(
            sampling.Decision.RECORD_AND_SAMPLE if keep else sampling.Decision.DROP,
            {"sampler.attr": "yes"} if keep else None,
        )

    def get_description(self):
        return "Custom"


def test_python_callback_sampler(exporter):
    sampler = Custom()
    p = rustotel.TracerProvider(sampler=sampler, shutdown_on_exit=False)
    from opentelemetry.sdk.trace.export import SimpleSpanProcessor

    p.add_span_processor(SimpleSpanProcessor(exporter))
    t = p.get_tracer("t")
    attrs = {"a": 1}
    with t.start_as_current_span("keep", attributes=attrs, kind=SpanKind.SERVER):
        pass
    t.start_span("drop").end()
    assert [s.name for s in exporter.get_finished_spans()] == ["keep"]
    assert dict(exporter.get_finished_spans()[0].attributes) == {"sampler.attr": "yes"}
    ctx, trace_id, name, kind, attributes, links = sampler.calls[0]
    assert ctx is None and name == "keep" and kind is SpanKind.SERVER and attributes is attrs and links == ()
    p.shutdown()


def test_sampler_exception_propagates():
    class Boom(sampling.Sampler):
        def should_sample(self, *a, **k):
            raise RuntimeError("sampler broke")

        def get_description(self):
            return "boom"

    p = rustotel.TracerProvider(sampler=Boom(), shutdown_on_exit=False)
    with pytest.raises(RuntimeError, match="sampler broke"):
        p.get_tracer("t").start_span("x")
    p.shutdown()


def test_builtin_samplers_are_native():
    from rustotel import _convert

    for s in (sampling.ALWAYS_ON, sampling.ALWAYS_OFF, sampling.DEFAULT_ON, sampling.TraceIdRatioBased(0.5), sampling.ParentBasedTraceIdRatio(0.1)):
        assert isinstance(_convert.sampler_to_native(s), _native.Sampler)


def test_custom_id_generator(exporter):
    class Gen(IdGenerator):
        def generate_span_id(self):
            return 0x1234

        def generate_trace_id(self):
            return 0xABCD

    p = rustotel.TracerProvider(id_generator=Gen(), shutdown_on_exit=False)
    s = p.get_tracer("t").start_span("x")
    ctx = s.get_span_context()
    assert (ctx.trace_id, ctx.span_id) == (0xABCD, 0x1234)
    assert ctx.trace_flags == 0x01  # no RANDOM_TRACE_ID for a custom generator
    p.shutdown()


def test_python_processor_hooks(provider, tracer):
    events = []

    class Proc(SpanProcessor):
        def on_start(self, span, parent_context=None):
            span.set_attribute("from.proc", True)
            events.append(("start", span.name, parent_context))

        def on_end(self, span):
            events.append(("end", span.name, dict(span.attributes)))

    provider.add_span_processor(Proc())
    with tracer.start_as_current_span("p"):
        pass
    assert events[0][:2] == ("start", "p")
    assert events[1] == ("end", "p", {"from.proc": True})
    assert provider.force_flush(100) is True


def test_diag_goes_to_python_logging_without_borrow_conflict(tracer, caplog):
    seen = []

    class Handler(logging.Handler):
        def emit(self, record):
            seen.append(record.getMessage())
            span.set_attribute("reentrant", 1)  # touches the span from inside logging

    span = tracer.start_span("d")
    h = Handler()
    logging.getLogger("opentelemetry.attributes").addHandler(h)
    try:
        span.set_attribute("bad", object())
    finally:
        logging.getLogger("opentelemetry.attributes").removeHandler(h)
    assert seen and "Invalid type `<class 'object'>`" in seen[0]
    assert span.attributes["reentrant"] == 1
    span.end()
    span.set_attribute("late", 1)


def test_end_twice_and_after_end(tracer, exporter, caplog):
    s = tracer.start_span("e")
    s.end()
    with caplog.at_level(logging.WARNING):
        s.end()
    assert len(exporter.get_finished_spans()) == 1


def test_get_tracer_identity_and_disabled(monkeypatch):
    p = rustotel.TracerProvider(shutdown_on_exit=False)
    assert p.get_tracer("a", "1") is p.get_tracer("a", "1")
    assert p.get_tracer("a", "1") is not p.get_tracer("a", "2")
    assert p.get_tracer("a", attributes={"k": 1}) is not p.get_tracer("a")
    assert p.get_tracer("").instrumentation_info.name == ""
    monkeypatch.setenv("OTEL_SDK_DISABLED", "true")
    assert isinstance(rustotel.TracerProvider(shutdown_on_exit=False).get_tracer("a"), trace.NoOpTracer)
    p.shutdown()


def test_tracer_configurator_disables_tracer():
    from opentelemetry.sdk.trace import _TracerConfig

    p = rustotel.TracerProvider(shutdown_on_exit=False, _tracer_configurator=lambda scope: _TracerConfig(is_enabled=scope.name != "off"))
    assert not p.get_tracer("off").start_span("x").is_recording()
    assert p.get_tracer("on").start_span("x").is_recording()
    p.shutdown()


def test_resource_property_and_fork_refresh(exporter, monkeypatch):
    from opentelemetry.sdk.resources import Resource

    monkeypatch.setenv("OTEL_EXPERIMENTAL_RESOURCE_DETECTORS", "process")

    res = Resource.create({"service.name": "svc", "k": "v"})
    p = rustotel.TracerProvider(resource=res, shutdown_on_exit=False)
    assert p.resource is res
    s = p.get_tracer("t").start_span("x")
    assert s.resource is res
    p._handle_fork()
    assert p.resource.attributes["process.pid"] == os.getpid()
    assert p.get_tracer("t").start_span("y").resource is p.resource


def test_fork_child_exports_with_new_ids_and_pid(tmp_path):
    code = r"""
import os, sys
import rustotel
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
exp = InMemorySpanExporter()
p = rustotel.TracerProvider(shutdown_on_exit=False)
p.add_span_processor(SimpleSpanProcessor(exp))
t = p.get_tracer("t")
parent_id = t.start_span("x").get_span_context().span_id
r, w = os.pipe()
pid = os.fork()
if pid == 0:
    s = t.start_span("y")
    os.write(w, f"{s.get_span_context().span_id}:{s.resource.attributes['process.pid']}:{os.getpid()}".encode())
    os._exit(0)
os.close(w)
os.waitpid(pid, 0)
child_id, rpid, cpid = os.read(r, 100).decode().split(":")
assert rpid == cpid
nxt = t.start_span("z").get_span_context().span_id
assert len({parent_id, int(child_id), nxt}) == 3
print("ok")
"""
    env = dict(os.environ, OTEL_EXPERIMENTAL_RESOURCE_DETECTORS="process")
    out = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, env=env, timeout=60)
    assert out.stdout.strip() == "ok", out.stderr


def test_gc_of_spans_and_weakref(tracer):
    import weakref

    s = tracer.start_span("w")
    r = weakref.ref(s)
    del s
    gc.collect()
    assert r() is None


def test_parent_identity_links_and_batch_validation(tracer):
    root = tracer.start_span("root")
    child = tracer.start_span("child", context=trace.set_span_in_context(root))
    assert child.parent is root.get_span_context()
    child.add_link(None)
    assert child.links == ()
    link = trace.Link(trace.SpanContext(1, 2, False), {str(i): i for i in range(130)})
    linked = tracer.start_span("l", links=[link, None])
    assert linked.links[0].dropped_attributes == 2
    from rustotel.export import BatchSpanProcessor, OTLPSpanExporter

    exp = OTLPSpanExporter(endpoint="http://127.0.0.1:1/v1/traces")
    for kwargs in ({"max_queue_size": -5}, {"schedule_delay_millis": -5}, {"max_export_batch_size": -5}, {"max_export_batch_size": 99999}):
        with pytest.raises(ValueError):
            BatchSpanProcessor(exp, **kwargs)
    BatchSpanProcessor(exp).shutdown()  # exporter was not consumed by the failed attempts
