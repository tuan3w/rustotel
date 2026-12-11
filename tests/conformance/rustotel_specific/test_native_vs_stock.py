# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""rustotel-specific conformance: native conversion paths vs the stock SDK.

Not an upstream file. ``rustotel.TracerProvider`` converts the stock samplers,
id generator and span limits into native objects; anything else is called back
from Rust. These tests assert that a rustotel tracer takes the *same decision*
as a stock ``opentelemetry.sdk.trace.TracerProvider`` given the same sampler
and parent context, for every parent kind (local/remote x sampled/not) and for
Python-callback samplers / id generators.
"""

import unittest

import rustotel
from opentelemetry import trace as trace_api
from opentelemetry.sdk.trace import TracerProvider as StockTracerProvider
from opentelemetry.sdk.trace import sampling
from opentelemetry.sdk.trace.id_generator import IdGenerator

SAMPLERS = {
    "always_on": sampling.ALWAYS_ON,
    "always_off": sampling.ALWAYS_OFF,
    "default_on": sampling.DEFAULT_ON,
    "default_off": sampling.DEFAULT_OFF,
    "ratio_0": sampling.TraceIdRatioBased(0.0),
    "ratio_half": sampling.TraceIdRatioBased(0.5),
    "ratio_1": sampling.TraceIdRatioBased(1.0),
    "parent_based_on": sampling.ParentBased(sampling.ALWAYS_ON),
    "parent_based_off": sampling.ParentBased(sampling.ALWAYS_OFF),
    "parent_based_ratio": sampling.ParentBasedTraceIdRatio(0.25),
    "parent_based_custom": sampling.ParentBased(
        root=sampling.ALWAYS_OFF,
        remote_parent_sampled=sampling.ALWAYS_OFF,
        remote_parent_not_sampled=sampling.ALWAYS_ON,
        local_parent_sampled=sampling.TraceIdRatioBased(0.5),
        local_parent_not_sampled=sampling.ALWAYS_ON,
    ),
    "record_only": sampling.StaticSampler(sampling.Decision.RECORD_ONLY),
    "always_record_off": sampling.AlwaysRecordSampler(sampling.ALWAYS_OFF),
    "always_record_on": sampling.AlwaysRecordSampler(sampling.ALWAYS_ON),
    "always_record_ratio": sampling.AlwaysRecordSampler(sampling.TraceIdRatioBased(0.5)),
    "always_record_parent_based": sampling.AlwaysRecordSampler(sampling.DEFAULT_OFF),
}

TRACE_STATE = trace_api.TraceState([("k", "v")])


def parents():
    yield "no_parent", None
    for remote in (False, True):
        for sampled in (False, True):
            flags = trace_api.TraceFlags(
                trace_api.TraceFlags.SAMPLED if sampled else trace_api.TraceFlags.DEFAULT
            )
            ctx = trace_api.set_span_in_context(
                trace_api.NonRecordingSpan(
                    trace_api.SpanContext(
                        0x1234567890ABCDEF1234567890ABCDEF,
                        0x1234567890ABCDEF,
                        is_remote=remote,
                        trace_flags=flags,
                        trace_state=TRACE_STATE,
                    )
                )
            )
            yield f"{'remote' if remote else 'local'}_{'sampled' if sampled else 'unsampled'}", ctx


def observe(provider, ctx):
    span = provider.get_tracer("parity").start_span(
        "s", context=ctx, attributes={"a": 1}, kind=trace_api.SpanKind.SERVER
    )
    sc = span.get_span_context()
    return {
        "recording": span.is_recording(),
        "sampled": sc.trace_flags.sampled,
        "trace_state": sc.trace_state,
        "attributes": dict(getattr(span, "attributes", None) or {}),
        "is_remote": sc.is_remote,
    }


class TestSamplerDecisionParity(unittest.TestCase):
    def test_native_sampler_conversion_matches_stock(self):
        for sname, sampler in SAMPLERS.items():
            for pname, ctx in parents():
                with self.subTest(sampler=sname, parent=pname):
                    stock = observe(
                        StockTracerProvider(sampler=sampler, shutdown_on_exit=False), ctx
                    )
                    # a fixed trace id would make ratio samplers deterministic only
                    # for children; for roots both draw random ids, so compare
                    # the ratio samplers on parented spans / extremes only
                    if ctx is None and sname in {"ratio_half", "parent_based_ratio", "parent_based_custom", "always_record_ratio"}:
                        continue
                    ours = observe(
                        rustotel.TracerProvider(sampler=sampler, shutdown_on_exit=False), ctx
                    )
                    self.assertEqual(ours, stock)

    def test_ratio_sampler_decides_on_the_trace_id_like_stock(self):
        class FixedIds(IdGenerator):
            def __init__(self, trace_id):
                self.trace_id = trace_id

            def generate_span_id(self):
                return 0x1111111111111111

            def generate_trace_id(self):
                return self.trace_id

        for rate in (0.0, 1e-9, 0.25, 0.5, 0.999999, 1.0):
            sampler = sampling.TraceIdRatioBased(rate)
            for trace_id in (0x1, 0x7FFFFFFFFFFFFFFF, 0x8000000000000000, 0xFFFFFFFFFFFFFFFF, 1 << 120):
                with self.subTest(rate=rate, trace_id=hex(trace_id)):
                    ids = FixedIds(trace_id)
                    stock = StockTracerProvider(
                        sampler=sampler, id_generator=ids, shutdown_on_exit=False
                    ).get_tracer("t").start_span("s")
                    ours = rustotel.TracerProvider(
                        sampler=sampler, id_generator=ids, shutdown_on_exit=False
                    ).get_tracer("t").start_span("s")
                    self.assertEqual(ours.is_recording(), stock.is_recording())
                    self.assertEqual(
                        ours.get_span_context().trace_flags.sampled,
                        stock.get_span_context().trace_flags.sampled,
                    )

    def test_python_sampler_callback_decides_and_adds_attributes(self):
        calls = []

        class MySampler(sampling.Sampler):
            def should_sample(
                self, parent_context, trace_id, name, kind=None, attributes=None, links=None, trace_state=None
            ):
                calls.append((name, kind, dict(attributes or {}), len(links or ())))
                if name == "drop":
                    return sampling.SamplingResult(sampling.Decision.DROP)
                return sampling.SamplingResult(
                    sampling.Decision.RECORD_AND_SAMPLE,
                    {"sampler.attr": "yes"},
                    trace_api.TraceState([("vendor", "x")]),
                )

            def get_description(self):
                return "MySampler"

        provider = rustotel.TracerProvider(sampler=MySampler(), shutdown_on_exit=False)
        tracer = provider.get_tracer("cb")
        kept = tracer.start_span("keep", attributes={"a": 1}, kind=trace_api.SpanKind.CLIENT)
        dropped = tracer.start_span("drop")
        self.assertTrue(kept.is_recording())
        # like the stock SDK, the sampler's result attributes ARE the span's
        # initial attributes (samplers copy the ones they were given)
        self.assertEqual(dict(kept.attributes), {"sampler.attr": "yes"})
        self.assertEqual(kept.get_span_context().trace_state.get("vendor"), "x")
        self.assertFalse(dropped.is_recording())
        self.assertFalse(dropped.get_span_context().trace_flags.sampled)
        self.assertEqual(calls[0][0], "keep")
        self.assertEqual(calls[0][1], trace_api.SpanKind.CLIENT)
        self.assertEqual(calls[0][2], {"a": 1})
        self.assertIs(provider.sampler.__class__, MySampler)


class TestIdGeneratorCallback(unittest.TestCase):
    def test_python_id_generator_is_called_and_flags_follow_is_trace_id_random(self):
        class Counting(IdGenerator):
            def __init__(self, random_flag):
                self.n = 0
                self.random_flag = random_flag

            def generate_span_id(self):
                self.n += 1
                return 0x1000 + self.n

            def generate_trace_id(self):
                return 0xABCDEF

            def is_trace_id_random(self):
                return self.random_flag

        for random_flag in (True, False):
            with self.subTest(random_flag=random_flag):
                gen = Counting(random_flag)
                tracer = rustotel.TracerProvider(id_generator=gen, shutdown_on_exit=False).get_tracer("ids")
                root = tracer.start_span("root")
                child = tracer.start_span("child", trace_api.set_span_in_context(root))
                self.assertEqual(root.get_span_context().trace_id, 0xABCDEF)
                self.assertEqual(root.get_span_context().span_id, 0x1001)
                self.assertEqual(child.get_span_context().span_id, 0x1002)
                self.assertEqual(child.parent.span_id, 0x1001)
                self.assertEqual(root.get_span_context().trace_flags.random_trace_id, random_flag)
                self.assertEqual(
                    child.get_span_context().trace_flags.random_trace_id, random_flag
                )
                self.assertTrue(root.get_span_context().trace_flags.sampled)

    def test_default_ids_are_valid_random_and_flag_set(self):
        tracer = rustotel.TracerProvider(shutdown_on_exit=False).get_tracer("ids")
        seen = set()
        for _ in range(200):
            ctx = tracer.start_span("s").get_span_context()
            self.assertTrue(ctx.is_valid)
            self.assertTrue(ctx.trace_flags.sampled)
            self.assertTrue(ctx.trace_flags.random_trace_id)
            self.assertEqual(int(trace_api.format_trace_id(ctx.trace_id), 16), ctx.trace_id)
            seen.add(ctx.trace_id)
        self.assertEqual(len(seen), 200)
