# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Golden fixture generator for the rustotel OTLP encoder.

Builds the scenarios below with the real opentelemetry-python SDK objects (1.44.0 and 1.45.3 give the same bytes), serialises them
with the stock encoder (`encode_spans(...).SerializePartialToString()`, exactly what
`OTLPSpanExporter.export` sends) and writes `<scenario>.bin` next to this file. The Rust tests
in `tests/golden.rs` rebuild every scenario by hand from the same recipe and assert byte
equality with these fixtures.

Run (any python with opentelemetry-sdk + opentelemetry-exporter-otlp-proto-common 1.44 or 1.45):

    python crates/rustotel-otlp/tests/golden/gen_golden.py

The scenario recipes MUST stay in sync with `tests/golden.rs`.
"""

import logging
import pathlib

from opentelemetry.exporter.otlp.proto.common._internal import (
    _encode_attributes,
    _encode_value,
)
from opentelemetry.exporter.otlp.proto.common.trace_encoder import encode_spans
from opentelemetry.proto.resource.v1.resource_pb2 import Resource as PB2Resource
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import Event, ReadableSpan
from opentelemetry.sdk.trace import _Span as SDKSpan
from opentelemetry.sdk.util import BoundedList
from opentelemetry.sdk.util.instrumentation import InstrumentationScope
from opentelemetry.attributes import BoundedAttributes
from opentelemetry.trace import Link, SpanKind, TraceFlags
from opentelemetry.trace.span import SpanContext, TraceState
from opentelemetry.trace.status import Status, StatusCode

HERE = pathlib.Path(__file__).resolve().parent
logging.disable(logging.CRITICAL)  # the "Failed to encode key" errors are expected

TRACE_ID = 0x3E0C63257DE34C926F9EFCD03927272E
BASE = 683647322 * 10**9


def ctx(trace_id=TRACE_ID, span_id=0x34BF92DEEFC58C92, remote=False, flags=TraceFlags.SAMPLED, state=None):
    return SpanContext(trace_id, span_id, remote, TraceFlags(flags), state)


def span(name, context=None, parent=None, resource=None, attributes=None, events=(), links=(),
         kind=SpanKind.INTERNAL, status=Status(StatusCode.UNSET), start=BASE, end=BASE + 1000,
         scope=None):
    return ReadableSpan(
        name=name,
        context=context or ctx(),
        parent=parent,
        resource=resource if resource is not None else Resource({}),
        attributes=attributes,
        events=events,
        links=links,
        kind=kind,
        status=status,
        start_time=start,
        end_time=end,
        instrumentation_scope=scope,
    )


def bounded(maxlen, items):
    return BoundedAttributes(maxlen=maxlen, attributes=items)


SCENARIOS = {}


def scenario(fn):
    SCENARIOS[fn.__name__] = fn
    return fn


# ---- ported from test_trace_encoder.py::TestOTLPTraceEncoder::test_encode_spans -------------
@scenario
def exhaustive():
    parent_span_context = SpanContext(TRACE_ID, 0x1111111111111111, is_remote=True)
    other_context = SpanContext(TRACE_ID, 0x2222222222222222, is_remote=False)
    starts = [BASE + d * 10**6 for d in (0, 150, 300, 400, 500, 600)]
    ends = [s + d * 10**6 for s, d in zip(starts, (50, 100, 200, 300, 400, 500))]

    span1 = SDKSpan(
        name="test-span-1",
        context=SpanContext(TRACE_ID, 0x34BF92DEEFC58C92, is_remote=False, trace_flags=TraceFlags(TraceFlags.SAMPLED)),
        parent=parent_span_context,
        events=(Event(name="event0", timestamp=BASE + 50 * 10**6,
                      attributes={"annotation_bool": True, "annotation_string": "annotation_test", "key_float": 0.3}),),
        links=(Link(context=other_context, attributes={"key_bool": True}),),
        resource=Resource({}, "resource_schema_url"),
    )
    span1.start(start_time=starts[0])
    span1.set_attribute("key_bool", False)
    span1.set_attribute("key_string", "hello_world")
    span1.set_attribute("key_float", 111.22)
    span1.set_status(Status(StatusCode.ERROR, "Example description"))
    span1.end(end_time=ends[0])

    span2 = SDKSpan(name="test-span-2", context=parent_span_context, parent=None,
                    resource=Resource(attributes={"key_resource": "some_resource"}))
    span2.start(start_time=starts[1])
    span2.end(end_time=ends[1])

    span3 = SDKSpan(name="test-span-3", context=other_context, parent=None,
                    resource=Resource(attributes={"key_resource": "some_resource"}))
    span3.start(start_time=starts[2])
    span3.set_attribute("key_string", "hello_world")
    span3.end(end_time=ends[2])

    span4 = SDKSpan(name="test-span-4", context=other_context, parent=None,
                    resource=Resource({}, "resource_schema_url"),
                    instrumentation_scope=InstrumentationScope(name="name", version="version"))
    span4.start(start_time=starts[3])
    span4.end(end_time=ends[3])

    span5 = SDKSpan(name="test-span-5", context=other_context, parent=None,
                    resource=Resource(attributes={"key_resource": "another_resource"}, schema_url="resource_schema_url"),
                    instrumentation_scope=InstrumentationScope(name="scope_1_name", version="scope_1_version",
                                                               schema_url="scope_1_schema_url"))
    span5.start(start_time=starts[4])
    span5.end(end_time=ends[4])

    span6 = SDKSpan(name="test-span-6", context=other_context, parent=None,
                    resource=Resource(attributes={"key_resource": "another_resource"}, schema_url="resource_schema_url"),
                    instrumentation_scope=InstrumentationScope(name="scope_2_name", version="scope_2_version",
                                                               schema_url="scope_2_schema_url",
                                                               attributes={"one": "1", "two": 2}))
    span6.start(start_time=starts[5])
    span6.end(end_time=ends[5])
    return [span1, span2, span3, span4, span5, span6]


@scenario
def empty_request():
    return []


@scenario
def minimal_span():
    return [span("s", ctx(1, 1), start=1, end=2)]


@scenario
def unended_span():
    return [
        ReadableSpan(name="running", context=ctx(), resource=Resource({}), start_time=None, end_time=None),
        ReadableSpan(name="started", context=ctx(span_id=2), resource=Resource({}), start_time=7, end_time=None),
        ReadableSpan(name="zero_times", context=ctx(span_id=3), resource=Resource({}), start_time=0, end_time=0),
    ]


# ---- ported from test_trace_encoder.py::test_encode_status_code_translations and span kinds --
@scenario
def kinds_and_statuses():
    out = []
    for i, kind in enumerate([SpanKind.INTERNAL, SpanKind.SERVER, SpanKind.CLIENT, SpanKind.PRODUCER, SpanKind.CONSUMER]):
        out.append(span(f"kind-{kind.name}", ctx(span_id=10 + i), kind=kind))
    statuses = [
        Status(StatusCode.UNSET),
        Status(StatusCode.OK),
        Status(StatusCode.ERROR),
        Status(StatusCode.ERROR, "boom"),
        Status(StatusCode.ERROR, ""),
        Status(StatusCode.ERROR, "x" * 200),
        Status(StatusCode.ERROR, "ünïcode ☃ " * 30),
    ]
    for i, status in enumerate(statuses):
        out.append(span(f"status-{i}", ctx(span_id=100 + i), status=status))
    return out


def attribute_value_cases():
    return {
        "str": "world",
        "str_empty": "",
        "str_unicode": "héllo ☃ 日本語 \U0001f600",
        "str_127": "a" * 127,
        "str_128": "b" * 128,
        "bool_true": True,
        "bool_false": False,
        "int_zero": 0,
        "int_one": 1,
        "int_neg": -1,
        "int_128": 128,
        "int_max": 2**63 - 1,
        "int_min": -(2**63),
        "float": 3.14,
        "float_zero": 0.0,
        "float_negzero": -0.0,
        "float_inf": float("inf"),
        "float_ninf": float("-inf"),
        "float_nan": float("nan"),
        "float_tiny": 5e-324,
        "bytes": b"x00\x01\x02",
        "bytes_empty": b"",
        "bytes_all": bytes(range(256)),
        "list_str": ["hola", "bonjour"],
        "list_str_empty_elems": ["", "a", ""],
        "list_int": [1, 2],
        "list_int_edge": [0, -1, 2**63 - 1],
        "list_float": [1.4, 2.4],
        "list_bool": [True, False],
        "list_empty": [],
        "list_none": [None, "a", None],
        "list_bytes": [b"x", b""],
        "list_nested": [[1, 2], ["a"], []],
        "tuple": (1, 2),
        "none": None,
        "map": {"k": "v", "n": {"x": 1, "y": [True]}, "e": {}},
        "": "empty key",
    }


# values the SDK keeps after `_clean_attribute` (what spans really carry): no bytes (decoded to
# str), no nested sequences, no mappings, no None, no empty key.
CLEAN_KEYS = [
    "str", "str_empty", "str_unicode", "str_127", "str_128", "bool_true", "bool_false", "int_zero", "int_one",
    "int_neg", "int_128", "int_max", "int_min", "float", "float_zero", "float_negzero", "float_inf", "float_ninf",
    "float_nan", "float_tiny", "list_str", "list_str_empty_elems", "list_int", "list_int_edge", "list_float",
    "list_bool", "list_empty", "list_none", "tuple",
]


def clean_attribute_cases():
    cases = attribute_value_cases()
    return {k: cases[k] for k in CLEAN_KEYS}


@scenario
def attribute_values():
    return [span("attrs", attributes=bounded(None, clean_attribute_cases()))]


@scenario
def attribute_values_events_links_resource():
    cases = clean_attribute_cases()
    return [
        span(
            "attrs-everywhere",
            resource=Resource(cases, "https://schema/res"),
            attributes=bounded(None, cases),
            events=(Event("e", bounded(None, cases), BASE + 1),),
            links=(Link(ctx(span_id=9), bounded(None, cases)),),
            scope=InstrumentationScope("scope", "1.0", "https://schema/scope", cases),
        )
    ]


def bigint_attribute_cases():
    # kept by the SDK (`_clean_attribute` accepts any int) but not encodable: the whole key is skipped
    return {
        "a": 1,
        "big": 2**70,
        "neg": -(2**70),
        "just_over": 2**63,
        "just_under": -(2**63) - 1,
        "list_big": [1, 2**64],
        "ok_max": 2**63 - 1,
        "ok_min": -(2**63),
        "b": "x",
    }


@scenario
def bigint_attributes():
    cases = bigint_attribute_cases()
    return [
        span(
            "bigint",
            resource=Resource(cases),
            attributes=bounded(None, cases),
            events=(Event("e", bounded(None, cases), BASE + 1),),
            links=(Link(ctx(span_id=9), bounded(None, cases)),),
            scope=InstrumentationScope("scope", "1.0", None, cases),
        )
    ]


@scenario
def trace_state_and_ids():
    return [
        span("ts-two", ctx(state=TraceState([("a", "1"), ("b", "2")]))),
        span("ts-one", ctx(span_id=2, state=TraceState([("congo", "t61rcWkgMzE")]))),
        span("ts-empty", ctx(span_id=3, state=TraceState())),
        span("ids-max", ctx(trace_id=2**128 - 1, span_id=2**64 - 1)),
        span("ids-small", ctx(trace_id=1, span_id=1)),
        span("ids-zero", ctx(trace_id=0, span_id=0), parent=ctx(trace_id=0, span_id=0)),
        span("flags-0", ctx(span_id=4, flags=0)),
        span("flags-3", ctx(span_id=5, flags=3)),
    ]


@scenario
def remote_flags():
    return [
        span("no-parent", ctx(span_id=1)),
        span("local-parent", ctx(span_id=2), parent=ctx(span_id=0xAAAA, remote=False)),
        span("remote-parent", ctx(span_id=3), parent=ctx(span_id=0xBBBB, remote=True)),
        span(
            "links",
            ctx(span_id=4),
            links=(
                Link(ctx(span_id=0xC1, remote=False)),
                Link(ctx(span_id=0xC2, remote=True), {"k": "v"}),
                Link(ctx(span_id=0xC3, remote=True, state=TraceState([("a", "b")])), None),
            ),
        ),
    ]


@scenario
def events_links_dropped():
    events = BoundedList(2)
    for i in range(6):
        events.append(Event(f"event-{i}", {"i": i}, BASE + i))
    links = BoundedList(1)
    for i in range(3):
        links.append(Link(ctx(span_id=0x100 + i), {"i": i}))
    attrs = bounded(3, {f"k{i}": i for i in range(8)})
    ev_attrs = bounded(1, {"a": 1, "b": 2, "c": 3})
    link_attrs = bounded(2, {"a": "1", "b": "2", "c": "3", "d": "4"})
    return [
        span("dropped", attributes=attrs, events=events, links=links),
        span(
            "inner-dropped",
            ctx(span_id=2),
            events=(Event("noisy", ev_attrs, BASE + 5), Event("", None, 0), Event("t0", {"x": 1}, 0)),
            links=(Link(ctx(span_id=0x77), link_attrs),),
        ),
    ]


@scenario
def exception_event():
    stack = "Traceback (most recent call last):\n" + '  File "app.py", line 10, in handler\n    raise ValueError("boom")\n' * 40 + "ValueError: boom\n"
    return [
        span(
            "request",
            kind=SpanKind.SERVER,
            status=Status(StatusCode.ERROR, "ValueError: boom"),
            events=(
                Event(
                    "exception",
                    {
                        "exception.type": "ValueError",
                        "exception.message": "boom",
                        "exception.stacktrace": stack,
                        "exception.escaped": "False",
                    },
                    BASE + 10,
                ),
            ),
        )
    ]


def res(name, **extra):
    return Resource({"service.name": name, **extra})


@scenario
def grouping():
    a1 = res("A")
    a2 = Resource({"x": 1, "y": 2})
    a3 = Resource({"y": 2, "x": 1})  # equal to a2, different insertion order
    b = res("B")
    a_schema = Resource({"service.name": "A"}, "https://schema/r")  # same attributes, different schema
    s1 = InstrumentationScope("s1", "1")
    s1_equal = InstrumentationScope("s1", "1")
    s2 = InstrumentationScope("s2", "1", "https://schema/s")
    s1_v2 = InstrumentationScope("s1", "2")
    s3a = InstrumentationScope("s3", None, None, {"p": 1, "q": 2})
    s3b = InstrumentationScope("s3", None, None, {"q": 2, "p": 1})  # equal attributes, other order
    s3c = InstrumentationScope("s3", None, None, {"p": 1})
    order = [
        (a1, s1), (b, s1), (a1, s2), (a1, s1_equal), (b, s2), (a1, s1_v2),
        (a2, s3a), (a3, s3b), (a_schema, s1), (a3, s3c), (b, s1_equal), (a2, s1),
    ]
    return [span(f"g{i}", ctx(span_id=i + 1), resource=r, scope=sc) for i, (r, sc) in enumerate(order)]


@scenario
def scope_variants():
    scopes = [
        InstrumentationScope("only-name"),
        InstrumentationScope("empty-version", ""),
        InstrumentationScope("", None, "https://schema/only"),
        InstrumentationScope("full", "1.2.3", "https://schema/full", {"a": "b", "n": 1, "l": [1, 2]}),
        InstrumentationScope("opentelemetry.instrumentation.asgi", "0.65b0", "https://opentelemetry.io/schemas/1.11.0"),
    ]
    return [span(f"scope-{i}", ctx(span_id=i + 1), scope=sc) for i, sc in enumerate(scopes)]


@scenario
def resource_variants():
    return [
        span("r-empty-attrs", ctx(span_id=1), resource=Resource({})),
        span("r-schema-only", ctx(span_id=2), resource=Resource({}, "https://schema/r")),
        span("r-many", ctx(span_id=3), resource=Resource({f"attr.{i}": f"value-{i}" * (i + 1) for i in range(30)})),
    ]


@scenario
def large_span():
    return [
        span("n" * 20000, ctx(span_id=1), attributes={"big": "v" * 70000, "small": 1}),
        span("after", ctx(span_id=2)),
    ]


def big_batch_span(i, resource, scope):
    return span(
        f"GET /items/{i}",
        ctx(trace_id=0x1000 + i, span_id=0x2000 + i),
        parent=ctx(trace_id=0x1000 + i, span_id=0x3000 + i, remote=(i % 3 == 0)),
        resource=resource,
        scope=scope,
        kind=SpanKind(1 + i % 4),
        attributes={"i": i, "s": "x" * (i % 50), "f": i / 7.0, "b": i % 2 == 0},
        start=BASE + i * 1000,
        end=BASE + i * 1000 + 500 + i,
    )


@scenario
def big_batch():
    resource = Resource({"service.name": "big", "k": "v"})
    scope = InstrumentationScope("big.scope", "1")
    return [big_batch_span(i, resource, scope) for i in range(1500)]


@scenario
def big_batch_grouped():
    resources = [Resource({"service.name": f"svc{j}"}) for j in range(3)]
    scopes = [InstrumentationScope(f"scope{j}", "1") for j in range(2)]
    return [big_batch_span(i, resources[(i * 7) % 3], scopes[(i // 3) % 2]) for i in range(700)]


@scenario
def server_span():
    """The production shape: a SERVER span of the asgi instrumentation + a CLIENT child."""
    resource = Resource(
        {
            "telemetry.sdk.language": "python",
            "telemetry.sdk.name": "opentelemetry",
            "telemetry.sdk.version": "1.44.0",
            "service.name": "example-api",
            "service.version": "1.0.0",
            "deployment.environment": "dev",
            "host.name": "app-1",
            "process.pid": 4242,
        }
    )
    asgi = InstrumentationScope("opentelemetry.instrumentation.asgi", "0.65b0", "https://opentelemetry.io/schemas/1.11.0")
    sqla = InstrumentationScope("opentelemetry.instrumentation.sqlalchemy", "0.65b0")
    out = []
    for i in range(20):
        tid = 0x4BF92F3577B34DA6A3CE929D0E0E4736 + i
        server = span(
            "GET /api/v1/projects/{project_id}/items",
            ctx(tid, 0x00F067AA0BA902B7 + i, state=TraceState([("dd", "s:1;p:abcdef")])),
            parent=ctx(tid, 0xAAAAAAAAAAAAAAAA, remote=True),
            resource=resource,
            scope=asgi,
            kind=SpanKind.SERVER,
            attributes={
                "http.scheme": "https",
                "http.host": "api.example.com",
                "net.host.port": 443,
                "http.flavor": "1.1",
                "http.target": f"/api/v1/projects/{i}/items",
                "http.url": f"https://api.example.com/api/v1/projects/{i}/items?page=1",
                "http.method": "GET",
                "http.server_name": "api.example.com",
                "http.user_agent": "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36",
                "net.peer.ip": "203.0.113.7",
                "net.peer.port": 51000 + i,
                "http.route": "/api/v1/projects/{project_id}/items",
                "http.status_code": 200,
                "enduser.id": f"user-{i}",
            },
            status=Status(StatusCode.UNSET),
            start=BASE + i * 10**7,
            end=BASE + i * 10**7 + 4 * 10**6,
        )
        db = span(
            "SELECT appdb",
            ctx(tid, 0x1000 + i),
            parent=ctx(tid, 0x00F067AA0BA902B7 + i),
            resource=resource,
            scope=sqla,
            kind=SpanKind.CLIENT,
            attributes={
                "db.system": "postgresql",
                "db.name": "appdb",
                "db.statement": "SELECT items.id, items.name FROM items WHERE items.project_id = $1 LIMIT $2",
                "db.user": "appdb",
                "net.peer.name": "127.0.0.1",
                "net.peer.port": 5433,
            },
            start=BASE + i * 10**7 + 10**6,
            end=BASE + i * 10**7 + 3 * 10**6,
        )
        out.extend([db, server])
    return out


# ---- seeded pseudo-random batches (the same LCG is implemented in tests/golden.rs) ------------
class Rng:
    MASK = (1 << 64) - 1

    def __init__(self, seed):
        self.x = seed

    def next(self):
        self.x = (self.x * 6364136223846793005 + 1442695040888963407) & self.MASK
        return self.x >> 33

    def below(self, n):
        return self.next() % n

    def wide(self):  # 62 bits
        a = self.next()
        b = self.next()
        return (a << 31) | b


def fuzz_attrs(r, max_count):
    out = {}
    for j in range(r.below(max_count)):
        kind = r.below(9)
        if kind == 0:
            v = ("s%d" % r.below(1000)) * r.below(30)
        elif kind == 1:
            v = r.below(2) == 0
        elif kind == 2:
            v = r.wide() - (1 << 61)
        elif kind == 3:
            v = (r.next() % 10**9) / 7.0
        elif kind == 4:
            v = [("e%d" % r.below(100)) for _ in range(r.below(5))]
        elif kind == 5:
            v = [r.wide() - (1 << 61) for _ in range(r.below(5))]
        elif kind == 6:
            v = [r.below(2) == 0 for _ in range(r.below(5))]
        elif kind == 7:
            v = [(r.next() % 1000) / 8.0 for _ in range(r.below(5))]
        else:
            v = "z" * (120 + r.below(20))
        out["k%d" % j] = v
    return out


def fuzz_batch(seed, count):
    r = Rng(seed)
    resources = [
        Resource({"service.name": "fuzz%d" % j, "n": j, "p": "x" * (j * 60)}, "https://schema/r" if j == 2 else None)
        for j in range(3)
    ]
    scopes = [
        InstrumentationScope("fuzz.scope%d" % j, "1.%d" % j, "https://schema/s" if j == 1 else None, {"sa": j} if j == 2 else None)
        for j in range(3)
    ]
    out = []
    for i in range(count):
        if r.below(40) == 0:
            name = "n%d" % i + "x" * (16370 + r.below(30))
        else:
            name = "n%d" % i + "x" * r.below(300)
        trace_id = (r.wide() << 66) | (r.wide() << 4) | r.below(16)
        span_id = (r.wide() << 2) | 1
        pk = r.below(3)
        parent = None
        if pk == 1:
            parent = SpanContext(trace_id, r.wide() | 1, False, TraceFlags(1))
        elif pk == 2:
            parent = SpanContext(trace_id, r.wide() | 1, True, TraceFlags(1))
        kind = SpanKind(r.below(5))
        sk = r.below(4)
        if sk == 0:
            status = Status(StatusCode.UNSET)
        elif sk == 1:
            status = Status(StatusCode.OK)
        elif sk == 2:
            status = Status(StatusCode.ERROR, "e" * r.below(200))
        else:
            status = Status(StatusCode.ERROR)
        start = r.wide() + 1
        end = None if r.below(10) == 0 else start + r.below(10**9)
        attributes = bounded(None, fuzz_attrs(r, 8))
        events = []
        for _ in range(r.below(3)):
            events.append(Event("ev%d" % r.below(50), bounded(None, fuzz_attrs(r, 3)), start + r.below(1000)))
        links = []
        for _ in range(r.below(2)):
            links.append(Link(SpanContext(trace_id, r.wide() | 1, r.below(2) == 0, TraceFlags(1)), bounded(None, fuzz_attrs(r, 3))))
        state = TraceState([("k", "v%d" % i)]) if r.below(4) == 0 else None
        res = resources[r.below(3)]
        sc = scopes[r.below(3)]
        out.append(
            ReadableSpan(
                name=name,
                context=SpanContext(trace_id, span_id, False, TraceFlags(r.below(4)), state),
                parent=parent,
                resource=res,
                attributes=attributes,
                events=events,
                links=links,
                kind=kind,
                status=status,
                start_time=start,
                end_time=end,
                instrumentation_scope=sc,
            )
        )
    return out


for _seed in (1, 2, 3):
    SCENARIOS["fuzz_%d" % _seed] = (lambda seed: (lambda: fuzz_batch(seed, 300)))(_seed)


# ---- ported from test_attribute_encoder.py --------------------------------------------------
def encode_attributes_bytes(attributes):
    return PB2Resource(attributes=_encode_attributes(attributes)).SerializePartialToString()


class CallingStrRaisesException:
    def __str__(self):
        raise ValueError("Cannot encode")


def write_all():
    for name, fn in SCENARIOS.items():
        data = encode_spans(fn()).SerializePartialToString()
        (HERE / f"{name}.bin").write_bytes(data)
        print(f"{name}.bin {len(data)} bytes")
    # test_encode_attributes_all_kinds
    all_kinds = {
        "a": 1,
        "b": 3.14,
        "c": False,
        "hello": "world",
        "greet": ["hola", "bonjour"],
        "data": [1, 2],
        "data_granular": [1.4, 2.4],
        "binary_data": b"x00\x01\x02",
    }
    (HERE / "attr_all_kinds.bin").write_bytes(encode_attributes_bytes(all_kinds))
    # test_encode_attributes_error_logs_key
    (HERE / "attr_error_skips_key.bin").write_bytes(
        encode_attributes_bytes({"a": 1, "bad_key": CallingStrRaisesException(), "b": 2})
    )
    # raw encoder input the SDK would have cleaned away (nested sequences, mappings, None, bytes)
    (HERE / "attrs_uncleaned.bin").write_bytes(encode_attributes_bytes(attribute_value_cases()))
    (HERE / "attrs_unsupported_nested.bin").write_bytes(
        encode_attributes_bytes({"a": 1, "bad": object(), "nested_bad": [1, object()], "map_bad": {"k": object()}, "b": 2})
    )
    # `_encode_value` bodies (AnyValue messages), one file per case
    for key, value in attribute_value_cases().items():
        if key == "":
            continue
        (HERE / f"any_{key}.bin").write_bytes(_encode_value(value).SerializePartialToString())
    print("attribute fixtures written")


if __name__ == "__main__":
    write_all()
