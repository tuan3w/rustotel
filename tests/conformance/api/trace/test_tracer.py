# Copyright The OpenTelemetry Authors
# SPDX-License-Identifier: Apache-2.0
# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""opentelemetry-api ``Tracer`` contract, run against a rustotel tracer.

Upstream runs these against ``NoOpTracer``; the same API-level assertions are
made here on the spans of a rustotel tracer (what instrumentations see).
"""

import asyncio
from unittest import TestCase

import rustotel
from opentelemetry.sdk.trace.export.in_memory_span_exporter import (
    InMemorySpanExporter,
)
from opentelemetry.trace import (
    INVALID_SPAN,
    Span,
    Tracer,
    get_current_span,
)

from conformance.support import export, new_tracer


class TestTracer(TestCase):
    def setUp(self):
        self.tracer = new_tracer()

    def test_start_span(self):
        with self.tracer.start_span("") as span:
            self.assertIsInstance(span, Span)

    def test_start_as_current_span_context_manager(self):
        with self.tracer.start_as_current_span("") as span:
            self.assertIsInstance(span, Span)

    def test_start_as_current_span_decorator(self):
        # adapted: instead of a hand-written ``MockTracer`` recording call
        # order, the decorator of a real rustotel tracer is run on a sync and
        # an async function: the function runs inside a current, recording
        # span which is ended (and exported) when the function returns.
        memory = InMemorySpanExporter()
        provider = rustotel.TracerProvider(shutdown_on_exit=False)
        provider.add_span_processor(export.SimpleSpanProcessor(memory))
        tracer = provider.get_tracer(__name__)
        self.assertIsInstance(tracer, Tracer)
        calls = []

        # test 1 : sync function
        @tracer.start_as_current_span("name")
        def function_sync(data: str) -> int:
            calls.append(("inside", get_current_span().is_recording()))
            calls.append(("name", get_current_span().name))
            return len(data)

        res = function_sync("123")
        self.assertEqual(res, 3)
        self.assertEqual(calls, [("inside", True), ("name", "name")])
        self.assertEqual([s.name for s in memory.get_finished_spans()], ["name"])
        self.assertIs(get_current_span(), INVALID_SPAN)

        # test 2 : async function
        memory.clear()
        calls.clear()

        @tracer.start_as_current_span("name")
        async def function_async(data: str) -> int:
            calls.append(("inside", get_current_span().is_recording()))
            await asyncio.sleep(0)
            calls.append(("name", get_current_span().name))
            return len(data)

        res = asyncio.run(function_async("123"))
        self.assertEqual(res, 3)
        self.assertEqual(calls, [("inside", True), ("name", "name")])
        self.assertEqual([s.name for s in memory.get_finished_spans()], ["name"])
        self.assertIs(get_current_span(), INVALID_SPAN)

    def test_get_current_span(self):
        # adapted: upstream asserts the NoOp span ignores attributes
        # (not recording); a rustotel span records them
        with self.tracer.start_as_current_span("test") as span:
            get_current_span().set_attribute("test", "test")
            self.assertTrue(span.is_recording())
            self.assertIs(get_current_span(), span)
            self.assertEqual(span.attributes["test"], "test")
