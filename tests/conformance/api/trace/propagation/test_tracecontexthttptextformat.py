# Copyright The OpenTelemetry Authors
# SPDX-License-Identifier: Apache-2.0
# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""W3C trace context propagation with rustotel spans on both ends.

The propagator itself is the stock ``TraceContextTextMapPropagator`` (rustotel
only sees ``opentelemetry-api``); the upstream tests of its parsing rules are
``n.a.``. What is ported are the two scenarios where a span of the SDK under
test is involved: injecting a rustotel span and continuing an extracted
remote parent with a rustotel tracer.
"""

import unittest

from opentelemetry import trace
from opentelemetry.trace.propagation import tracecontext

from conformance.support import new_tracer

FORMAT = tracecontext.TraceContextTextMapPropagator()


class TestTraceContextFormat(unittest.TestCase):
    TRACE_ID = int("12345678901234567890123456789012", 16)  # type:int
    SPAN_ID = int("1234567890123456", 16)  # type:int

    def test_headers_with_tracestate(self):
        """When there is a traceparent and tracestate header, data from
        both is carried over to the rustotel child span, and re-injected.
        """
        traceparent_value = (
            f"00-{format(self.TRACE_ID, '032x')}-"
            f"{format(self.SPAN_ID, '016x')}-01"
        )
        tracestate_value = "foo=1,bar=2,baz=3"
        ctx = FORMAT.extract(
            {
                "traceparent": [traceparent_value],
                "tracestate": [tracestate_value],
            },
        )
        remote = trace.get_current_span(ctx).get_span_context()
        self.assertEqual(remote.trace_id, self.TRACE_ID)
        self.assertEqual(remote.span_id, self.SPAN_ID)
        self.assertEqual(remote.trace_state, {"foo": "1", "bar": "2", "baz": "3"})
        self.assertTrue(remote.is_remote)

        tracer = new_tracer()
        with tracer.start_as_current_span("server", context=ctx) as span:
            span_context = span.get_span_context()
            self.assertEqual(span_context.trace_id, self.TRACE_ID)
            self.assertEqual(span.parent.span_id, self.SPAN_ID)
            self.assertTrue(span.parent.is_remote)
            self.assertNotEqual(span_context.span_id, self.SPAN_ID)
            self.assertEqual(
                span_context.trace_state, {"foo": "1", "bar": "2", "baz": "3"}
            )
            self.assertFalse(span_context.is_remote)
            self.assertTrue(span_context.trace_flags.sampled)

            output: dict[str, str] = {}
            FORMAT.inject(output)
            self.assertEqual(
                output["traceparent"],
                f"00-{format(self.TRACE_ID, '032x')}-"
                f"{format(span_context.span_id, '016x')}-01",
            )
            for pair in ["foo=1", "bar=2", "baz=3"]:
                self.assertIn(pair, output["tracestate"])
            self.assertEqual(output["tracestate"].count(","), 2)

    def test_no_send_empty_tracestate(self):
        """If the tracestate is empty, do not set the header (rustotel span)."""
        output: dict[str, str] = {}
        tracer = new_tracer()
        with tracer.start_as_current_span("root") as span:
            FORMAT.inject(output)
            span_context = span.get_span_context()
        self.assertTrue("traceparent" in output)
        self.assertFalse("tracestate" in output)
        # 1.44: root spans carry SAMPLED | RANDOM_TRACE_ID => flags "03"
        self.assertEqual(
            output["traceparent"],
            f"00-{format(span_context.trace_id, '032x')}-"
            f"{format(span_context.span_id, '016x')}-03",
        )
