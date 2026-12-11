# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Scenario battery for the stock-vs-rustotel span-shape parity tests.

A scenario is a function ``fn(provider) -> observations|None`` (sync or ``async def``) that only
uses the opentelemetry-api plus the provider handed in; the very same function runs against the
stock SDK ``TracerProvider`` and against ``rustotel.TracerProvider`` (each in its own
subprocess, see ``runner.py``). ``observations`` (JSON-able, no raw ids/timestamps) is compared
too, so API-visible behaviour (is_recording, trace flags, ...) is covered as well.
"""
from __future__ import annotations

import asyncio
import contextvars
import threading
from dataclasses import dataclass, field
from typing import Callable

from opentelemetry import baggage, context, trace
from opentelemetry.trace import Link, SpanContext, SpanKind, Status, StatusCode, TraceFlags, TraceState
from opentelemetry.trace.propagation.tracecontext import TraceContextTextMapPropagator

T0 = 1_700_000_000_000_000_000  # fixed epoch ns for the deterministic scenarios
S = 1_000_000_000

SCENARIOS: dict[str, "Scenario"] = {}
INSTR: dict[str, "Scenario"] = {}  # real instrumentations (scenarios_instr.py)


@dataclass
class Scenario:
    name: str
    fn: Callable
    env: dict[str, str] = field(default_factory=dict)
    kwargs: Callable[[], dict] | None = None  # TracerProvider kwargs, built inside the subprocess
    strict: bool = False  # byte-for-byte comparison of the raw request bodies
    expect_spans: int | None = None  # sanity check on both sides (None = do not check)


def scenario(name=None, *, env=None, kwargs=None, strict=False, expect_spans=None, registry=None):
    def deco(fn):
        nm = name or fn.__name__.removeprefix("sc_")
        (SCENARIOS if registry is None else registry)[nm] = Scenario(nm, fn, env or {}, kwargs, strict, expect_spans)
        return fn

    return deco


class SeqIds:
    """Deterministic IdGenerator (counter based): trace ids 0x1000+n, span ids 0x10+n."""

    def __init__(self) -> None:
        self.t = 0
        self.s = 0

    def generate_span_id(self) -> int:
        self.s += 1
        return 0xA0 + self.s

    def generate_trace_id(self) -> int:
        self.t += 1
        return 0xABCDEF00_00000000_00000000_00000000 + self.t

    def is_trace_id_random(self) -> bool:
        return False


def seq_ids():
    from opentelemetry.sdk.trace.id_generator import IdGenerator

    class _Ids(SeqIds, IdGenerator):
        pass

    return _Ids()


def fixed_resource(**extra):
    from opentelemetry.sdk.resources import Resource

    # Resource(...) not Resource.create(): create() adds a random service.instance.id (SDK >= 1.40)
    return Resource({"service.name": "parity-svc", "deployment.environment": "test", "telemetry.sdk.version": "1.44.0", **extra})


def strict_kwargs():
    return {"id_generator": seq_ids(), "resource": fixed_resource()}


def remote_ctx(sampled=True, tracestate=None, trace_id=0x0AF7651916CD43DD8448EB211C80319C, span_id=0xB7AD6B7169203331):
    sc = SpanContext(
        trace_id, span_id, True, TraceFlags(1 if sampled else 0), TraceState.from_header([tracestate]) if tracestate else None
    )
    return trace.set_span_in_context(trace.NonRecordingSpan(sc))


def obs_span(span) -> dict:
    """API-visible state of a span, without ids/timestamps."""
    sc = span.get_span_context()
    return {
        "recording": span.is_recording(),
        "valid": sc.is_valid,
        "remote": sc.is_remote,
        "flags": int(sc.trace_flags),
        "sampled": bool(sc.trace_flags.sampled),
        "tracestate": sc.trace_state.to_header() if sc.trace_state else "",
    }


# =========================================================================== basic structure


@scenario(expect_spans=4)
def sc_nested_sync(provider):
    tracer = provider.get_tracer("parity.basic", "1.2.3")
    obs = {}
    with tracer.start_as_current_span("root", kind=SpanKind.SERVER, attributes={"http.method": "GET", "n": 1}) as root:
        obs["root"] = obs_span(root)
        obs["current_is_root"] = trace.get_current_span() is root
        with tracer.start_as_current_span("child-a") as a:
            obs["a"] = obs_span(a)
            with tracer.start_as_current_span("grandchild"):
                pass
        with tracer.start_as_current_span("child-b"):
            obs["inside_b_current_not_root"] = trace.get_current_span() is not root
    obs["after"] = trace.get_current_span() is trace.INVALID_SPAN
    return obs


@scenario(expect_spans=3)
def sc_start_span_manual_parenting(provider):
    tracer = provider.get_tracer("parity.manual")
    root = tracer.start_span("root")
    ctx = trace.set_span_in_context(root)
    c1 = tracer.start_span("c1", context=ctx)
    c2 = tracer.start_span("c2", context=trace.set_span_in_context(c1))
    c2.end()
    c1.end()
    root.end()
    # an unended span must never be exported
    tracer.start_span("never-ended")
    return {"c2_flags": obs_span(c2)}


@scenario(expect_spans=7)
def sc_asyncio_tasks(provider):
    tracer = provider.get_tracer("parity.async")

    async def leaf(i):
        with tracer.start_as_current_span(f"leaf-{i}", attributes={"i": i}):
            await asyncio.sleep(0)
            with tracer.start_as_current_span(f"leaf-{i}-inner"):
                await asyncio.sleep(0)

    async def main():
        with tracer.start_as_current_span("main"):
            await asyncio.gather(leaf(0), leaf(1))
            t = asyncio.create_task(leaf(2))
            await t
        # the task context copy must not leak into this context
        return {"after": trace.get_current_span() is trace.INVALID_SPAN}

    return asyncio.run(main())


@scenario(expect_spans=3)
def sc_threads_copy_context(provider):
    tracer = provider.get_tracer("parity.threads")
    results = []

    def work(i):
        with tracer.start_as_current_span(f"thread-{i}"):
            results.append(i)

    with tracer.start_as_current_span("parent"):
        ctxs = [contextvars.copy_context() for _ in range(2)]
        ths = [threading.Thread(target=ctx.run, args=(work, i)) for i, ctx in enumerate(ctxs)]
        for t in ths:
            t.start()
        for t in ths:
            t.join()
    return {"results": sorted(results)}


@scenario(expect_spans=2)
def sc_decorators(provider):
    tracer = provider.get_tracer("parity.deco")

    @tracer.start_as_current_span("sync-fn")
    def f(x):
        return x + 1

    @tracer.start_as_current_span("async-fn")
    async def g(x):
        await asyncio.sleep(0)
        return x + 2

    return {"f": f(1), "g": asyncio.run(g(1))}


@scenario(expect_spans=3)
def sc_instrumented_style(provider):
    """What the real instrumentations do: start_span + set_span_in_context + attach/detach + use_span."""
    tracer = provider.get_tracer("opentelemetry.instrumentation.fake", "0.65b0", "https://opentelemetry.io/schemas/1.11.0")
    span = tracer.start_span("GET /x", kind=SpanKind.SERVER, attributes={"http.method": "GET"})
    token = context.attach(trace.set_span_in_context(span))
    try:
        with trace.use_span(tracer.start_span("inner", kind=SpanKind.CLIENT), end_on_exit=True):
            trace.get_current_span().set_attribute("k", "v")
        trace.get_current_span().set_attribute("enduser.id", "user-1")
        with tracer.start_as_current_span("db", kind=SpanKind.CLIENT):
            pass
    finally:
        context.detach(token)
        span.end()


@scenario(expect_spans=5)
def sc_many_kinds(provider):
    tracer = provider.get_tracer("parity.kinds")
    for k in (SpanKind.INTERNAL, SpanKind.SERVER, SpanKind.CLIENT, SpanKind.PRODUCER, SpanKind.CONSUMER):
        tracer.start_span(f"kind-{k.name}", kind=k).end()
    return {"kinds": [k.name for k in SpanKind]}


@scenario(expect_spans=3)
def sc_odd_span_names(provider):
    tracer = provider.get_tracer("parity.names")
    tracer.start_span("a-very-long-name-" + "x" * 500).end()
    tracer.start_span("unicode-名前-🚀-ñ").end()
    tracer.start_span("").end()


# =========================================================================== errors and exceptions


@scenario(expect_spans=3)
def sc_exception_in_start_as_current_span(provider):
    tracer = provider.get_tracer("parity.exc")
    try:
        with tracer.start_as_current_span("boom") as sp:
            raise ValueError("bad value")
    except ValueError:
        pass
    try:
        with tracer.start_as_current_span("outer"):
            with tracer.start_as_current_span("inner"):
                raise RuntimeError("nested")
    except RuntimeError:
        pass


@scenario(expect_spans=2)
def sc_exception_in_start_span_cm(provider):
    tracer = provider.get_tracer("parity.exc")
    try:
        with tracer.start_span("manual-boom"):
            raise KeyError("missing")
    except KeyError:
        pass
    # Span.__exit__ then the span is already ended: nothing more is recorded
    with tracer.start_span("manual-ok") as sp:
        sp.set_attribute("x", 1)


class CustomError(Exception):
    pass


@scenario(expect_spans=1)
def sc_record_exception_variants(provider):
    tracer = provider.get_tracer("parity.exc")
    with tracer.start_as_current_span("rec") as sp:
        try:
            raise ValueError("first")
        except ValueError as e:
            sp.record_exception(e)
            sp.record_exception(e, attributes={"extra": "a", "n": 2}, escaped=True)
            sp.record_exception(e, attributes={"exception.message": "overridden"})
        try:
            try:
                raise OSError("cause")
            except OSError as c:
                raise CustomError("with cause") from c
        except CustomError as e:
            sp.record_exception(e)
        sp.record_exception(Exception())  # empty message
        sp.record_exception(ValueError("üñí ✓"))
        sp.record_exception(ValueError("never raised, no traceback"), timestamp=T0)


@scenario(expect_spans=3)
def sc_exception_flags(provider):
    tracer = provider.get_tracer("parity.exc")
    for name, kw in (
        ("no-record", {"record_exception": False}),
        ("no-status", {"set_status_on_exception": False}),
        ("neither", {"record_exception": False, "set_status_on_exception": False}),
    ):
        try:
            with tracer.start_as_current_span(name, **kw):
                raise ValueError(name)
        except ValueError:
            pass


@scenario(expect_spans=2)
def sc_end_on_exit_false(provider):
    tracer = provider.get_tracer("parity.exc")
    with tracer.start_as_current_span("keep-open", end_on_exit=False) as sp:
        pass
    assert sp.is_recording()
    sp.end()
    s2 = tracer.start_span("use-span-noexit")
    try:
        with trace.use_span(s2, end_on_exit=False):
            raise ValueError("x")
    except ValueError:
        pass
    s2.end()


@scenario(expect_spans=1)
def sc_exception_in_decorated_function(provider):
    tracer = provider.get_tracer("parity.exc")

    @tracer.start_as_current_span("deco-boom")
    def f():
        raise ZeroDivisionError("division by zero")

    try:
        f()
    except ZeroDivisionError:
        pass


# =========================================================================== events / links / status


@scenario(expect_spans=1)
def sc_events_with_attributes(provider):
    tracer = provider.get_tracer("parity.events")
    with tracer.start_as_current_span("ev") as sp:
        sp.add_event("plain")
        sp.add_event("with-attrs", {"s": "v", "i": 1, "f": 1.5, "b": True, "l": [1, 2, 3], "ls": ("a", "b")})
        sp.add_event("explicit-time", timestamp=T0 + 5 * S)
        sp.add_event("same-name")
        sp.add_event("same-name", {"k": "second"})
        sp.add_event("bad-attr", {"ok": 1, "bad": {"nested": 1}, "mixed": [1, "a"]})
        sp.add_event("", {"empty": "name"})
        sp.add_event("none-attrs", None)


@scenario(expect_spans=2)
def sc_links(provider):
    tracer = provider.get_tracer("parity.links")
    other = tracer.start_span("other")
    local = other.get_span_context()
    other.end()
    remote = SpanContext(0x1234, 0x5678, True, TraceFlags(1), TraceState.from_header(["vendor=x"]))
    with tracer.start_as_current_span(
        "linked",
        links=[Link(local), Link(remote, {"l": "a", "n": 1}), Link(SpanContext(0x99, 0x98, False, TraceFlags(0)), {"loc": 1})],
    ) as sp:
        sp.add_link(remote, {"late": True})
        sp.add_link(SpanContext(0, 0, False))  # invalid: dropped by the SDK
    return {"links": len(sp.links)}


@scenario(expect_spans=7)
def sc_status(provider):
    tracer = provider.get_tracer("parity.status")
    obs = {}
    for name, ops in {
        "unset": [],
        "ok": [Status(StatusCode.OK)],
        "error-desc": [Status(StatusCode.ERROR, "it broke")],
        "error-then-ok": [Status(StatusCode.ERROR, "bad"), Status(StatusCode.OK)],
        "ok-then-error": [Status(StatusCode.OK), Status(StatusCode.ERROR, "late")],
        "ok-with-desc": [Status(StatusCode.OK, "desc ignored")],
        "error-then-unset": [Status(StatusCode.ERROR, "e"), Status(StatusCode.UNSET)],
    }.items():
        sp = tracer.start_span(name)
        for st in ops:
            sp.set_status(st)
        sp.end()
        obs[name] = [sp.status.status_code.name, sp.status.description]
    return obs


@scenario(expect_spans=3)
def sc_set_status_code_and_description_args(provider):
    tracer = provider.get_tracer("parity.status")
    s = tracer.start_span("a")
    s.set_status(StatusCode.ERROR, "plain code + description")
    s.end()
    s = tracer.start_span("b")
    s.set_status(StatusCode.OK, "ignored")
    s.end()
    s = tracer.start_span("c")
    s.set_status("not-a-status")  # SDK: ignored (type check)
    s.end()


# =========================================================================== attributes


@scenario(expect_spans=1)
def sc_attributes_all_types(provider):
    tracer = provider.get_tracer("parity.attrs")
    with tracer.start_as_current_span("attrs") as sp:
        sp.set_attribute("str", "value")
        sp.set_attribute("empty-str", "")
        sp.set_attribute("unicode", "ünï-名-🚀")
        sp.set_attribute("true", True)
        sp.set_attribute("false", False)
        sp.set_attribute("int", 42)
        sp.set_attribute("zero", 0)
        sp.set_attribute("neg", -7)
        sp.set_attribute("i64max", 2**63 - 1)
        sp.set_attribute("i64min", -(2**63))
        sp.set_attribute("float", 3.14)
        sp.set_attribute("float-zero", 0.0)
        sp.set_attribute("neg-zero", -0.0)
        sp.set_attribute("inf", float("inf"))
        sp.set_attribute("tiny", 5e-324)
        sp.set_attribute("bytes", b"\x00\x01\xff")  # invalid utf-8: warning, dropped
        sp.set_attribute("bytes-utf8", b"hello \xc3\xbc")
        sp.set_attribute("empty-bytes", b"")
        sp.set_attribute("l-str", ["a", "b", ""])
        sp.set_attribute("l-bool", [True, False])
        sp.set_attribute("l-int", [1, 2, 0])
        sp.set_attribute("l-float", [1.5, 0.0])
        sp.set_attribute("t-str", ("x", "y"))
        sp.set_attribute("empty-list", [])
        sp.set_attribute("empty-tuple", ())
        sp.set_attribute("l-none-mid", ["a", None, "b"])
        sp.set_attribute("l-none-first", [None, 1, 2])
        sp.set_attribute("l-all-none", [None, None])


@scenario(expect_spans=1)
def sc_attributes_nan_float(provider):
    tracer = provider.get_tracer("parity.attrs")
    with tracer.start_as_current_span("nan") as sp:
        sp.set_attribute("nan", float("nan"))
        sp.set_attribute("l-nan", [1.0, float("nan")])


@scenario(expect_spans=1)
def sc_attributes_invalid_values(provider):
    tracer = provider.get_tracer("parity.attrs")
    with tracer.start_as_current_span("invalid") as sp:
        sp.set_attribute("ok-before", 1)
        sp.set_attribute("object", object())
        sp.set_attribute("dict", {"a": 1})
        sp.set_attribute("set", {1, 2})
        sp.set_attribute("mixed", [1, "a"])
        sp.set_attribute("mixed-bool-int", [True, 1])
        sp.set_attribute("nested", [[1], [2]])
        sp.set_attribute("none", None)
        sp.set_attribute("", "empty-key")
        sp.set_attribute(None, "none-key")  # type: ignore[arg-type]
        sp.set_attribute(5, "int-key")  # type: ignore[arg-type]
        sp.set_attribute("ok-after", 2)
        sp.set_attributes({"a": 1, "bad": object(), "b": "x", 3: "k"})


@scenario(expect_spans=1)
def sc_attributes_subclass_values(provider):
    """Exact-type checks: subclasses are valid scalars but invalid sequence elements in the SDK."""
    import enum

    class MyStr(str):
        pass

    class MyInt(int):
        pass

    class E(enum.IntEnum):
        A = 1

    tracer = provider.get_tracer("parity.attrs")
    with tracer.start_as_current_span("subclass") as sp:
        sp.set_attribute("mystr", MyStr("s"))
        sp.set_attribute("myint", MyInt(3))
        sp.set_attribute("enum", E.A)
        sp.set_attribute("l-mystr", [MyStr("a")])
        sp.set_attribute("l-myint", [MyInt(1)])
        sp.set_attribute("l-enum", [E.A])


@scenario(expect_spans=2)
def sc_attributes_mappings_and_start_attrs(provider):
    from collections import OrderedDict
    from types import MappingProxyType

    tracer = provider.get_tracer("parity.attrs")
    sp = tracer.start_span("m", attributes=MappingProxyType({"a": 1, "b": [1, 2]}))
    sp.set_attributes(OrderedDict(c="x", d=True))
    sp.set_attributes({})
    sp.end()
    tracer.start_span("none-attrs", attributes=None).end()


@scenario(expect_spans=1)
def sc_attribute_overwrite_order(provider):
    tracer = provider.get_tracer("parity.attrs")
    with tracer.start_as_current_span("order", attributes={"a": 1, "b": 2, "c": 3}) as sp:
        sp.set_attribute("a", 10)  # existing key: moved to the end
        sp.set_attribute("d", 4)
        sp.set_attribute("b", "two")
        sp.set_attributes({"c": 30, "e": 5})


@scenario(expect_spans=1)
def sc_attributes_big_ints(provider):
    """ints within i64 only; the over-i64 behaviour is in `attr_int_overflow` (SDK exporter raises)."""
    tracer = provider.get_tracer("parity.attrs")
    with tracer.start_as_current_span("ints") as sp:
        sp.set_attribute("a", 2**31)
        sp.set_attribute("b", -(2**31) - 1)
        sp.set_attribute("c", 2**62)
        sp.set_attribute("l", [2**40, -(2**40)])


# =========================================================================== limits


LIMIT_ENV = {
    "OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT": "3",
    "OTEL_SPAN_EVENT_COUNT_LIMIT": "2",
    "OTEL_SPAN_LINK_COUNT_LIMIT": "2",
    "OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT": "1",
    "OTEL_LINK_ATTRIBUTE_COUNT_LIMIT": "1",
}


@scenario(env=LIMIT_ENV, expect_spans=2)
def sc_limits_counts_env(provider):
    tracer = provider.get_tracer("parity.limits")
    remote = SpanContext(0x1234, 0x5678, True, TraceFlags(1))
    with tracer.start_as_current_span(
        "limited",
        attributes={"a": 1, "b": 2},
        links=[Link(remote, {"x": 1, "y": 2}), Link(remote, {"z": 1}), Link(remote)],
    ) as sp:
        sp.set_attribute("c", 3)
        sp.set_attribute("d", 4)  # evicts the oldest ("a")
        sp.set_attribute("b", 22)  # existing key: delete + reinsert at end
        sp.set_attribute("e", 5)
        sp.add_event("e1", {"p": 1, "q": 2})
        sp.add_event("e2")
        sp.add_event("e3")  # evicts the oldest event
        sp.add_event("e4", {"only": 1})
        sp.add_link(remote, {"late": 1, "later": 2})
        sp.add_link(remote)
    with tracer.start_as_current_span("limited-set-attributes") as sp:
        sp.set_attributes({"k1": 1, "k2": 2, "k3": 3, "k4": 4, "k5": 5})


@scenario(
    env={"OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT": "0", "OTEL_SPAN_EVENT_COUNT_LIMIT": "0", "OTEL_SPAN_LINK_COUNT_LIMIT": "0"},
    expect_spans=1,
)
def sc_limits_zero(provider):
    tracer = provider.get_tracer("parity.limits")
    remote = SpanContext(0x1234, 0x5678, True, TraceFlags(1))
    with tracer.start_as_current_span("zero", attributes={"a": 1}, links=[Link(remote)]) as sp:
        sp.set_attribute("b", 2)
        sp.add_event("e")
        sp.add_link(remote)


@scenario(env={"OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT": "5", "OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT": "7"}, expect_spans=1)
def sc_limits_value_length_env(provider):
    tracer = provider.get_tracer("parity.limits")
    remote = SpanContext(0x1234, 0x5678, True, TraceFlags(1))
    with tracer.start_as_current_span("trunc", attributes={"at-start": "abcdefghij"}, links=[Link(remote, {"link": "abcdefghij"})]) as sp:
        sp.set_attribute("short", "abc")
        sp.set_attribute("exact", "abcde")
        sp.set_attribute("long", "abcdefghijklmnop")
        sp.set_attribute("unicode", "ñññññññññ")
        sp.set_attribute("list", ["abcdefgh", "ab", "abcdef"])
        sp.set_attribute("bytes", b"abcdefghij")
        sp.set_attribute("not-str", 1234567890123)
        sp.set_attributes({"many": "abcdefghij"})
        sp.add_event("ev", {"evattr": "abcdefghij"})
        sp.record_exception(ValueError("abcdefghij" * 10))


@scenario(env={"OTEL_ATTRIBUTE_COUNT_LIMIT": "2", "OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT": "4"}, expect_spans=1)
def sc_limits_generic_env(provider):
    tracer = provider.get_tracer("parity.limits")
    with tracer.start_as_current_span("generic") as sp:
        sp.set_attribute("a", "abcdefgh")
        sp.set_attribute("b", "xyz")
        sp.set_attribute("c", "qrstuvw")
        sp.add_event("ev", {"x": "abcdefgh", "y": 1, "z": 2})


@scenario(env={"OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT": "not-a-number", "OTEL_SPAN_EVENT_COUNT_LIMIT": "-5"})
def sc_limits_invalid_env(provider):
    tracer = provider.get_tracer("parity.limits")
    with tracer.start_as_current_span("badenv", attributes={"a": 1}) as sp:
        sp.add_event("e")


def _span_limits_kwargs():
    from opentelemetry.sdk.trace import SpanLimits

    return {"span_limits": SpanLimits(max_span_attributes=2, max_events=1, max_links=1, max_event_attributes=1, max_link_attributes=1, max_attribute_length=3)}


@scenario(kwargs=_span_limits_kwargs, expect_spans=1)
def sc_limits_span_limits_object(provider):
    tracer = provider.get_tracer("parity.limits")
    remote = SpanContext(0x1234, 0x5678, True, TraceFlags(1))
    with tracer.start_as_current_span("obj", attributes={"a": "abcdef", "b": 1, "c": 2}, links=[Link(remote, {"p": 1, "q": 2}), Link(remote)]) as sp:
        sp.add_event("e1", {"x": "abcdef", "y": 2})
        sp.add_event("e2")


# =========================================================================== sampling / propagation


@scenario("sampling_default_always_on", expect_spans=2)
def sc_unsampled_always_off(provider):
    tracer = provider.get_tracer("parity.sampling")
    obs = {}
    with tracer.start_as_current_span("off") as sp:
        obs["span"] = obs_span(sp)
        sp.set_attribute("x", 1)
        sp.add_event("e")
        sp.set_status(Status(StatusCode.ERROR, "x"))
        with tracer.start_as_current_span("off-child") as c:
            obs["child"] = obs_span(c)
            obs["same_trace"] = c.get_span_context().trace_id == sp.get_span_context().trace_id
    return obs


def _always_off():
    from opentelemetry.sdk.trace.sampling import ALWAYS_OFF

    return {"sampler": ALWAYS_OFF}


scenario("unsampled_always_off", kwargs=_always_off, expect_spans=0)(sc_unsampled_always_off)


def _ratio0():
    from opentelemetry.sdk.trace.sampling import TraceIdRatioBased

    return {"sampler": TraceIdRatioBased(0.0)}


scenario("unsampled_ratio_0", kwargs=_ratio0, expect_spans=0)(sc_unsampled_always_off)


def _ratio_half_ids():
    from opentelemetry.sdk.trace.sampling import TraceIdRatioBased

    return {"sampler": TraceIdRatioBased(0.5), "id_generator": seq_ids()}


@scenario(kwargs=_ratio_half_ids)
def sc_ratio_half_deterministic_ids(provider):
    tracer = provider.get_tracer("parity.sampling")
    obs = []
    for i in range(20):
        sp = tracer.start_span(f"r{i}")
        obs.append(sp.get_span_context().trace_flags.sampled)
        sp.end()
    return {"sampled": obs}


def _parentbased_default():
    from opentelemetry.sdk.trace.sampling import ALWAYS_ON, ParentBased

    return {"sampler": ParentBased(ALWAYS_ON)}


@scenario(kwargs=_parentbased_default, expect_spans=0)
def sc_parentbased_unsampled_remote_parent(provider):
    tracer = provider.get_tracer("parity.sampling")
    obs = {}
    with tracer.start_as_current_span("child-of-unsampled", context=remote_ctx(sampled=False, tracestate="a=1")) as sp:
        obs["child"] = obs_span(sp)
        with tracer.start_as_current_span("grandchild") as g:
            obs["grandchild"] = obs_span(g)
    return obs


@scenario(kwargs=_parentbased_default, expect_spans=2)
def sc_parentbased_sampled_remote_parent(provider):
    tracer = provider.get_tracer("parity.sampling")
    obs = {}
    with tracer.start_as_current_span("child-of-sampled", context=remote_ctx(sampled=True, tracestate="a=1,b=2")) as sp:
        obs["child"] = obs_span(sp)
        with tracer.start_as_current_span("grandchild") as g:
            obs["grandchild"] = obs_span(g)
    return obs


def _parentbased_ratio():
    from opentelemetry.sdk.trace.sampling import ParentBasedTraceIdRatio

    return {"sampler": ParentBasedTraceIdRatio(0.0)}


@scenario(kwargs=_parentbased_ratio, expect_spans=1)
def sc_parentbased_ratio_zero_root_and_sampled_parent(provider):
    tracer = provider.get_tracer("parity.sampling")
    obs = {}
    with tracer.start_as_current_span("root-dropped") as r:
        obs["root"] = obs_span(r)
    with tracer.start_as_current_span("sampled-remote", context=remote_ctx(sampled=True)) as s:
        obs["remote_sampled"] = obs_span(s)
    return obs


def _parentbased_custom_roots():
    from opentelemetry.sdk.trace.sampling import ALWAYS_OFF, ALWAYS_ON, ParentBased

    return {
        "sampler": ParentBased(
            ALWAYS_OFF,
            remote_parent_sampled=ALWAYS_OFF,
            remote_parent_not_sampled=ALWAYS_ON,
            local_parent_sampled=ALWAYS_ON,
            local_parent_not_sampled=ALWAYS_ON,
        )
    }


@scenario(kwargs=_parentbased_custom_roots, expect_spans=1)
def sc_parentbased_custom_delegates(provider):
    tracer = provider.get_tracer("parity.sampling")
    obs = {}
    with tracer.start_as_current_span("root-off") as r:
        obs["root"] = obs_span(r)
    with tracer.start_as_current_span("remote-unsampled-on", context=remote_ctx(sampled=False)) as s:
        obs["remote_unsampled"] = obs_span(s)
    with tracer.start_as_current_span("remote-sampled-off", context=remote_ctx(sampled=True)) as s:
        obs["remote_sampled"] = obs_span(s)
    return obs


@scenario(expect_spans=3)
def sc_parent_from_traceparent_with_tracestate(provider):
    tracer = provider.get_tracer("parity.propagation")
    prop = TraceContextTextMapPropagator()
    carrier = {
        "traceparent": "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        "tracestate": "congo=t61rcWkgMzE,rojo=00f067aa0ba902b7",
    }
    ctx = prop.extract(carrier)
    obs = {}
    with tracer.start_as_current_span("server", context=ctx, kind=SpanKind.SERVER) as sp:
        obs["server"] = obs_span(sp)
        out = {}
        prop.inject(out)
        # ids differ between runs; flags and tracestate must not
        obs["injected_flags"] = out["traceparent"].split("-")[3]
        obs["injected_version"] = out["traceparent"].split("-")[0]
        obs["injected_tracestate"] = out.get("tracestate")
        obs["same_trace_as_parent"] = out["traceparent"].split("-")[1] == "0af7651916cd43dd8448eb211c80319c"
        with tracer.start_as_current_span("client", kind=SpanKind.CLIENT) as c:
            obs["client"] = obs_span(c)
    with tracer.start_as_current_span("root-new-trace") as r:
        out = {}
        prop.inject(out)
        obs["root_flags"] = out["traceparent"].split("-")[3]
        obs["root"] = obs_span(r)
    return obs


@scenario(expect_spans=2)
def sc_parent_not_sampled_flag_but_always_on_default(provider):
    tracer = provider.get_tracer("parity.propagation")
    prop = TraceContextTextMapPropagator()
    for flags in ("00", "01", "03"):
        ctx = prop.extract({"traceparent": f"00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-{flags}"})
        # default sampler is ParentBased(ALWAYS_ON): 00 -> unsampled
        with tracer.start_as_current_span(f"parent-flags-{flags}", context=ctx) as sp:
            pass


@scenario(expect_spans=2)
def sc_invalid_and_empty_parent_context(provider):
    tracer = provider.get_tracer("parity.propagation")
    prop = TraceContextTextMapPropagator()
    # invalid traceparent: extract returns the unchanged context -> new root
    ctx = prop.extract({"traceparent": "garbage"})
    with tracer.start_as_current_span("root-from-garbage", context=ctx):
        pass
    # explicit INVALID_SPAN parent: root
    with tracer.start_as_current_span("root-from-invalid", context=trace.set_span_in_context(trace.INVALID_SPAN)) as sp:
        pass
    return {"parent": None}


@scenario(expect_spans=1)
def sc_baggage_untouched(provider):
    tracer = provider.get_tracer("parity.baggage")
    ctx = baggage.set_baggage("user", "alice")
    ctx = baggage.set_baggage("tenant", "t1", ctx)
    token = context.attach(ctx)
    try:
        with tracer.start_as_current_span("with-baggage") as sp:
            inside = dict(baggage.get_all())
            sp.set_attribute("baggage.seen", ",".join(sorted(inside)))
    finally:
        context.detach(token)
    return {"inside": inside, "after": dict(baggage.get_all())}


def _custom_sampler():
    from opentelemetry.sdk.trace.sampling import Decision, Sampler, SamplingResult

    class Adder(Sampler):
        def should_sample(self, parent_context, trace_id, name, kind=None, attributes=None, links=None, trace_state=None):
            if name == "drop-me":
                return SamplingResult(Decision.DROP)
            if name == "record-only":
                return SamplingResult(Decision.RECORD_ONLY, {"sampler.attr": "ro"})
            ts = trace.get_current_span(parent_context).get_span_context().trace_state
            ts = (ts or TraceState()).add("smp", "1")
            return SamplingResult(
                Decision.RECORD_AND_SAMPLE,
                {"sampler.added": "yes", "sampler.kind": kind.name if kind else "none", "sampler.nattrs": len(attributes or {}), "sampler.name": name},
                ts,
            )

        def get_description(self):
            return "Adder"

    return {"sampler": Adder()}


@scenario(kwargs=_custom_sampler, expect_spans=2)
def sc_custom_python_sampler(provider):
    tracer = provider.get_tracer("parity.sampler")
    obs = {}
    with tracer.start_as_current_span("keep", kind=SpanKind.CLIENT, attributes={"a": 1, "b": 2}) as sp:
        obs["keep"] = obs_span(sp)
        with tracer.start_as_current_span("child") as c:
            obs["child"] = obs_span(c)
    with tracer.start_as_current_span("drop-me") as d:
        obs["drop"] = obs_span(d)
    with tracer.start_as_current_span("record-only") as r:
        obs["record_only"] = obs_span(r)
        r.set_attribute("later", 1)
    return obs


def _custom_idgen():
    return {"id_generator": seq_ids()}


@scenario(kwargs=_custom_idgen, expect_spans=3)
def sc_custom_id_generator(provider):
    tracer = provider.get_tracer("parity.ids")
    obs = {}
    with tracer.start_as_current_span("a") as a:
        sc = a.get_span_context()
        obs["a"] = [hex(sc.trace_id), hex(sc.span_id), int(sc.trace_flags)]
        with tracer.start_as_current_span("b") as b:
            sc = b.get_span_context()
            obs["b"] = [hex(sc.trace_id), hex(sc.span_id), int(sc.trace_flags)]
    with tracer.start_as_current_span("c") as c:
        sc = c.get_span_context()
        obs["c"] = [hex(sc.trace_id), hex(sc.span_id), int(sc.trace_flags)]
    return obs


@scenario(expect_spans=1)
def sc_random_trace_id_flag(provider):
    """1.44: TraceFlags.RANDOM_TRACE_ID (0x02) is set on new spans next to SAMPLED."""
    tracer = provider.get_tracer("parity.flags")
    with tracer.start_as_current_span("root") as sp:
        return {"flags": int(sp.get_span_context().trace_flags), "random_flag": bool(int(sp.get_span_context().trace_flags) & 0x02)}


# =========================================================================== scopes / resource


@scenario(expect_spans=7)
def sc_instrumentation_scopes(provider):
    t1 = provider.get_tracer("scope.a")
    t1b = provider.get_tracer("scope.a")
    t2 = provider.get_tracer("scope.a", "1.0")
    t3 = provider.get_tracer("scope.a", "1.0", "https://opentelemetry.io/schemas/1.21.0")
    t4 = provider.get_tracer("scope.a", "1.0", "https://opentelemetry.io/schemas/1.21.0", {"scope.attr": "v", "n": 1})
    t5 = provider.get_tracer("scope.b", schema_url="https://example.com/s")
    t6 = provider.get_tracer("scope.c", attributes={"only": "attrs"})
    for i, t in enumerate((t1, t2, t3, t4, t5, t6, t1b)):
        t.start_span(f"s{i}").end()
    return {"cached": t1 is t1b, "diff_version": t1 is not t2, "t3_t4_distinct": t3 is not t4}


@scenario(expect_spans=3)
def sc_scope_empty_and_odd_names(provider):
    obs = {}
    for label, args in {"empty": ("",), "none": (None,), "unicode": ("名前",)}.items():
        try:
            t = provider.get_tracer(*args)
            t.start_span(f"{label}").end()
            obs[label] = "ok"
        except Exception as e:  # noqa: BLE001
            obs[label] = type(e).__name__
    return obs


@scenario(
    env={"OTEL_RESOURCE_ATTRIBUTES": "deployment.environment=prod,service.namespace=ns,team=a%20b,empty=", "OTEL_SERVICE_NAME": "svc-from-env"},
    expect_spans=1,
)
def sc_resource_from_env(provider):
    with provider.get_tracer("parity.resource").start_as_current_span("r"):
        pass
    return {"service": dict(provider.resource.attributes).get("service.name")}


@scenario(env={"OTEL_RESOURCE_ATTRIBUTES": "service.name=from-attrs,k=v"}, expect_spans=1)
def sc_resource_service_name_from_attrs(provider):
    with provider.get_tracer("parity.resource").start_as_current_span("r"):
        pass


def _resource_kwargs():
    from opentelemetry.sdk.resources import Resource

    return {
        "resource": Resource(
            {"service.name": "explicit", "int": 5, "bool": True, "float": 1.5, "list": ["a", "b"], "ilist": [1, 2]},
            schema_url="https://opentelemetry.io/schemas/1.21.0",
        )
    }


@scenario(kwargs=_resource_kwargs, expect_spans=1)
def sc_resource_explicit_with_schema_url(provider):
    with provider.get_tracer("parity.resource").start_as_current_span("r"):
        pass


@scenario(env={"OTEL_SDK_DISABLED": "true"}, expect_spans=0)
def sc_sdk_disabled(provider):
    tracer = provider.get_tracer("parity.disabled")
    with tracer.start_as_current_span("noop") as sp:
        return {"recording": sp.is_recording(), "valid": sp.get_span_context().is_valid}


# =========================================================================== span lifecycle


@scenario(expect_spans=2)
def sc_update_name_and_end_twice(provider):
    tracer = provider.get_tracer("parity.lifecycle")
    sp = tracer.start_span("original")
    sp.update_name("renamed")
    sp.end()
    sp.end()  # warning, ignored
    sp.update_name("after-end")  # ignored
    with tracer.start_as_current_span("cm") as c:
        c.update_name("cm-renamed")
    return {"name": sp.name}


@scenario(expect_spans=1)
def sc_mutations_after_end(provider):
    tracer = provider.get_tracer("parity.lifecycle")
    sp = tracer.start_span("ended", attributes={"a": 1})
    sp.end()
    sp.set_attribute("late", 1)
    sp.set_attributes({"late2": 2})
    sp.add_event("late-event")
    sp.add_link(SpanContext(1, 2, False))
    sp.set_status(Status(StatusCode.ERROR, "late"))
    sp.record_exception(ValueError("late"))
    sp.update_name("late-name")
    return {"recording": sp.is_recording(), "name": sp.name, "attrs": dict(sp.attributes)}


@scenario(expect_spans=3)
def sc_explicit_times(provider):
    tracer = provider.get_tracer("parity.times")
    sp = tracer.start_span("timed", start_time=T0)
    sp.add_event("ev", timestamp=T0 + S)
    sp.end(end_time=T0 + 2 * S)
    tracer.start_span("zero-duration", start_time=T0).end(end_time=T0)
    tracer.start_span("end-before-start", start_time=T0).end(end_time=T0 - S)  # SDK does not validate
    return {"start": sp.start_time, "end": sp.end_time}


@scenario(expect_spans=1)
def sc_read_api_after_end(provider):
    tracer = provider.get_tracer("parity.read", "9.9", "https://opentelemetry.io/schemas/1.21.0")
    remote = SpanContext(0x1234, 0x5678, True, TraceFlags(1))
    with tracer.start_as_current_span(
        "readable", kind=SpanKind.CLIENT, attributes={"a": 1, "l": [1, 2]}, links=[Link(remote, {"x": 1})], start_time=T0
    ) as sp:
        sp.add_event("e", {"k": "v"}, timestamp=T0 + 1)
        sp.set_status(Status(StatusCode.ERROR, "oops"))
    return {
        "name": sp.name,
        "kind": sp.kind.name,
        "attributes": {k: list(v) if isinstance(v, tuple) else v for k, v in sp.attributes.items()},
        "status": [sp.status.status_code.name, sp.status.description],
        "events": [[e.name, dict(e.attributes), e.timestamp] for e in sp.events],
        "links": [[l.context.trace_id, l.context.span_id, dict(l.attributes)] for l in sp.links],
        "parent": sp.parent,
        "start_time": sp.start_time,
        "scope": [sp.instrumentation_scope.name, sp.instrumentation_scope.version, sp.instrumentation_scope.schema_url],
        "dropped": [sp.dropped_attributes, sp.dropped_events, sp.dropped_links],
        "resource_service": dict(sp.resource.attributes).get("service.name"),
        "is_recording_after": sp.is_recording(),
    }


@scenario(expect_spans=1500)
def sc_many_spans_multiple_batches(provider):
    tracer = provider.get_tracer("parity.many")
    for i in range(1500):
        with tracer.start_as_current_span(f"s{i}") as sp:
            sp.set_attribute("i", i)


# =========================================================================== strict (byte-identical) scenarios
# deterministic ids (SeqIds), explicit timestamps, fixed resource; the raw request bodies must match byte for byte.


@scenario(kwargs=strict_kwargs, strict=True, expect_spans=5)
def sc_strict_nested_all_fields(provider):
    tracer = provider.get_tracer("strict.scope", "2.0.1", "https://opentelemetry.io/schemas/1.21.0")
    remote = SpanContext(0xAA, 0xBB, True, TraceFlags(1), TraceState.from_header(["v=1,w=2"]))
    with tracer.start_as_current_span(
        "root",
        kind=SpanKind.SERVER,
        attributes={"http.method": "GET", "http.status_code": 200, "ok": True, "ratio": 0.25, "tags": ["a", "b"], "nums": [1, 2], "none-list": ["x", None]},
        start_time=T0,
        links=[Link(remote, {"link.attr": "v"})],
    ) as root:
        root.set_attribute("enduser.id", "user-42")
        root.add_event("started", {"phase": 1}, timestamp=T0 + 10)
        with tracer.start_as_current_span("child", kind=SpanKind.CLIENT, start_time=T0 + 20) as child:
            child.set_status(Status(StatusCode.ERROR, "downstream failed"))
            child.add_event(
                "exception",
                {"exception.type": "ValueError", "exception.message": "boom", "exception.stacktrace": "Traceback...\nValueError: boom\n", "exception.escaped": True},
                timestamp=T0 + 30,
            )
            child.end(end_time=T0 + 40)
        root.set_status(Status(StatusCode.OK))
        root.end(end_time=T0 + 100)
    for kind in (SpanKind.PRODUCER, SpanKind.CONSUMER, SpanKind.INTERNAL):
        tracer.start_span(f"kind-{kind.name}", kind=kind, start_time=T0 + 200).end(end_time=T0 + 300)


@scenario(kwargs=strict_kwargs, strict=True, expect_spans=2)
def sc_strict_parent_remote_tracestate(provider):
    tracer = provider.get_tracer("strict.remote")
    ctx = remote_ctx(sampled=True, tracestate="congo=t61rcWkgMzE,rojo=00f067aa0ba902b7")
    with tracer.start_as_current_span("from-remote", context=ctx, kind=SpanKind.SERVER, start_time=T0) as sp:
        sp.end(end_time=T0 + 5)
    ctx2 = remote_ctx(sampled=True)
    tracer.start_span("from-remote-2", context=ctx2, start_time=T0).end(end_time=T0 + 5)


@scenario(kwargs=strict_kwargs, strict=True, expect_spans=1)
def sc_strict_attribute_zoo(provider):
    tracer = provider.get_tracer("strict.attrs")
    sp = tracer.start_span("zoo", start_time=T0)
    for k, v in {
        "s": "str",
        "empty": "",
        "uni": "ünï-名-🚀",
        "t": True,
        "f": False,
        "i": 7,
        "z": 0,
        "neg": -1,
        "max": 2**63 - 1,
        "min": -(2**63),
        "fl": 1.5,
        "fz": 0.0,
        "nz": -0.0,
        "inf": float("inf"),
        "b": b"utf8-bytes-\xc3\xbc",
        "b-bad-utf8": b"\x00\xff",
        "eb": b"",
        "ls": ["a", ""],
        "lb": [True, False],
        "li": [1, 0],
        "lf": [0.5, 0.0],
        "le": [],
        "ln": ["a", None],
        "lnn": [None],
    }.items():
        sp.set_attribute(k, v)
    sp.end(end_time=T0 + 1)


@scenario(kwargs=strict_kwargs, strict=True, expect_spans=1, env=LIMIT_ENV)
def sc_strict_limits_dropped_counts(provider):
    tracer = provider.get_tracer("strict.limits")
    remote = SpanContext(0x1234, 0x5678, True, TraceFlags(1))
    sp = tracer.start_span("dropped", start_time=T0, attributes={"a": 1, "b": 2, "c": 3, "d": 4}, links=[Link(remote, {"x": 1, "y": 2}), Link(remote), Link(remote)])
    for i in range(4):
        sp.add_event(f"e{i}", {"p": i, "q": i}, timestamp=T0 + i)
    sp.end(end_time=T0 + 10)


@scenario(kwargs=strict_kwargs, strict=True, expect_spans=3)
def sc_strict_status_matrix(provider):
    tracer = provider.get_tracer("strict.status")
    a = tracer.start_span("unset", start_time=T0)
    a.end(end_time=T0 + 1)
    b = tracer.start_span("ok", start_time=T0)
    b.set_status(Status(StatusCode.OK))
    b.end(end_time=T0 + 1)
    c = tracer.start_span("error", start_time=T0)
    c.set_status(Status(StatusCode.ERROR, "bad"))
    c.end(end_time=T0 + 1)


def _strict_sampler_kwargs():
    from opentelemetry.sdk.trace.sampling import Decision, Sampler, SamplingResult

    class AddAttrs(Sampler):
        def should_sample(self, parent_context, trace_id, name, kind=None, attributes=None, links=None, trace_state=None):
            return SamplingResult(Decision.RECORD_AND_SAMPLE, {"sampler.attr": "yes"}, TraceState([("k", "v")]))

        def get_description(self):
            return "AddAttrs"

    return {**strict_kwargs(), "sampler": AddAttrs()}


@scenario(kwargs=_strict_sampler_kwargs, strict=True, expect_spans=1)
def sc_strict_custom_sampler(provider):
    tracer = provider.get_tracer("strict.sampler")
    tracer.start_span("s", attributes={"mine": 1}, start_time=T0).end(end_time=T0 + 1)


@scenario(kwargs=strict_kwargs, strict=True, expect_spans=2, env={"OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT": "4"})
def sc_strict_value_length(provider):
    tracer = provider.get_tracer("strict.len")
    sp = tracer.start_span("trunc", start_time=T0, attributes={"long": "abcdefgh", "list": ["abcdefgh", "x"], "unicode": "ñññññññ"})
    sp.end(end_time=T0 + 1)
    tracer.start_span("none", start_time=T0).end(end_time=T0 + 1)


# ints outside i64: the stock encoder logs "Failed to encode key big" and drops only that attribute.
@scenario(expect_spans=3)
def sc_attr_int_overflow(provider):
    tracer = provider.get_tracer("parity.overflow")
    tracer.start_span("fine-before").end()
    sp = tracer.start_span("overflow")
    sp.set_attribute("big", 2**70)
    sp.end()
    tracer.start_span("fine-after").end()


# =========================================================================== more adversarial / environment-driven


def _sampler_body(provider):
    tracer = provider.get_tracer("parity.envsampler")
    obs = {}
    with tracer.start_as_current_span("root") as r:
        obs["root"] = obs_span(r)
        with tracer.start_as_current_span("child") as c:
            obs["child"] = obs_span(c)
    with tracer.start_as_current_span("remote-sampled", context=remote_ctx(sampled=True)) as s:
        obs["remote_sampled"] = obs_span(s)
    with tracer.start_as_current_span("remote-unsampled", context=remote_ctx(sampled=False)) as s:
        obs["remote_unsampled"] = obs_span(s)
    return obs


for _name, _env, _n in (
    ("env_sampler_always_off", {"OTEL_TRACES_SAMPLER": "always_off"}, 0),
    ("env_sampler_always_on", {"OTEL_TRACES_SAMPLER": "always_on"}, 4),
    ("env_sampler_parentbased_always_off", {"OTEL_TRACES_SAMPLER": "parentbased_always_off"}, 1),
    ("env_sampler_traceidratio_0", {"OTEL_TRACES_SAMPLER": "traceidratio", "OTEL_TRACES_SAMPLER_ARG": "0"}, 0),
    ("env_sampler_traceidratio_1", {"OTEL_TRACES_SAMPLER": "traceidratio", "OTEL_TRACES_SAMPLER_ARG": "1"}, 4),
    ("env_sampler_parentbased_traceidratio_0", {"OTEL_TRACES_SAMPLER": "parentbased_traceidratio", "OTEL_TRACES_SAMPLER_ARG": "0"}, 1),
    ("env_sampler_unknown_name", {"OTEL_TRACES_SAMPLER": "no_such_sampler"}, None),
    ("env_sampler_bad_ratio_arg", {"OTEL_TRACES_SAMPLER": "traceidratio", "OTEL_TRACES_SAMPLER_ARG": "abc"}, None),
):
    scenario(_name, env=_env, expect_spans=_n)(_sampler_body)


@scenario(expect_spans=2)
def sc_attr_lone_surrogate(provider):
    """Lone surrogates cannot be UTF-8 encoded: whatever the SDK pipeline does must be what rustotel does."""
    tracer = provider.get_tracer("parity.surrogate")
    tracer.start_span("before").end()
    sp = tracer.start_span("surrogate")
    sp.set_attribute("bad", "x\ud800y")
    sp.end()


@scenario(expect_spans=1)
def sc_after_shutdown(provider):
    tracer = provider.get_tracer("parity.shutdown")
    with tracer.start_as_current_span("before-shutdown"):
        pass
    provider.shutdown()
    with tracer.start_as_current_span("after-shutdown") as sp:
        return {"recording": sp.is_recording()}


@scenario(expect_spans=3)
def sc_force_flush_midway(provider):
    tracer = provider.get_tracer("parity.flush")
    tracer.start_span("a").end()
    ok1 = provider.force_flush(10000)
    tracer.start_span("b").end()
    tracer.start_span("c").end()
    ok2 = provider.force_flush(10000)
    return {"flush": [bool(ok1), bool(ok2)]}


@scenario(expect_spans=4)
def sc_to_thread_and_executor(provider):
    tracer = provider.get_tracer("parity.threads")

    def work(name):
        with tracer.start_as_current_span(name):
            pass

    async def main():
        with tracer.start_as_current_span("main"):
            await asyncio.to_thread(work, "to_thread")
            await asyncio.get_running_loop().run_in_executor(None, work, "executor-no-ctx")  # no context copy
            async with asyncio.TaskGroup() as tg:
                tg.create_task(asyncio.to_thread(work, "in-taskgroup"))

    asyncio.run(main())


@scenario(env={"OTEL_EXPORTER_OTLP_COMPRESSION": "gzip", "OTEL_EXPORTER_OTLP_HEADERS": "x-api-key=secret,x-tenant=t%201"}, expect_spans=2)
def sc_gzip_and_headers(provider):
    tracer = provider.get_tracer("parity.envelope")
    with tracer.start_as_current_span("a", attributes={"big": "x" * 5000}):
        with tracer.start_as_current_span("b"):
            pass


@scenario(env={"OTEL_BSP_MAX_EXPORT_BATCH_SIZE": "100", "OTEL_BSP_MAX_QUEUE_SIZE": "1000"}, expect_spans=250)
def sc_bsp_batch_size_env(provider):
    tracer = provider.get_tracer("parity.batch")
    for i in range(250):
        tracer.start_span(f"s{i}").end()


@scenario(env={"OTEL_BSP_MAX_QUEUE_SIZE": "5", "OTEL_BSP_MAX_EXPORT_BATCH_SIZE": "5"}, expect_spans=5)
def sc_bsp_queue_overflow_drops_oldest(provider):
    """Queue of 5, 20 spans ended without a chance to export (long schedule delay): which spans survive."""
    tracer = provider.get_tracer("parity.queue")
    spans = [tracer.start_span(f"s{i}") for i in range(20)]
    for s in spans:
        s.end()
