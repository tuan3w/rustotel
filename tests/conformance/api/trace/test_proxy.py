# Copyright The OpenTelemetry Authors
# SPDX-License-Identifier: Apache-2.0
# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""The ProxyTracer / late-configuration flow with a rustotel ``TracerProvider``.

This is the production path: instrumentations call ``trace.get_tracer`` at
import time (a ``ProxyTracer``), the provider is configured afterwards.
Upstream swaps in a ``TestProvider``; here the "real" provider is rustotel's.
"""

import unittest

import rustotel
from opentelemetry import trace
from opentelemetry.trace.span import Span

from conformance.support import reset_trace_globals


class TestProxy(unittest.TestCase):
    def setUp(self):
        reset_trace_globals()

    def tearDown(self):
        reset_trace_globals()

    def test_proxy_tracer(self):
        provider = trace.get_tracer_provider()
        # proxy provider
        self.assertIsInstance(provider, trace.ProxyTracerProvider)

        # provider returns proxy tracer
        tracer = provider.get_tracer("proxy-test")
        self.assertIsInstance(tracer, trace.ProxyTracer)

        with tracer.start_span("span1") as span:
            self.assertIsInstance(span, trace.NonRecordingSpan)

        with tracer.start_as_current_span("span2") as span:
            self.assertIsInstance(span, trace.NonRecordingSpan)

        # set a real provider
        real_provider = rustotel.TracerProvider(shutdown_on_exit=False)
        trace.set_tracer_provider(real_provider)

        # get_tracer_provider() now returns the real provider
        self.assertIs(trace.get_tracer_provider(), real_provider)

        # references to the old provider still work but return real tracer now
        real_tracer = provider.get_tracer("proxy-test")
        self.assertIsInstance(real_tracer, rustotel.Tracer)

        # reference to old proxy tracer now delegates to a real tracer and
        # creates real spans
        with tracer.start_span("") as span:
            self.assertIsInstance(span, rustotel.Span)
            self.assertTrue(span.is_recording())

    def test_late_config(self):
        # get a tracer and instrument a function as we would at the
        # root of a module
        tracer = trace.get_tracer("test")

        @tracer.start_as_current_span("span")
        def my_function() -> Span:
            return trace.get_current_span()

        # call function before configuring tracing provider, should
        # return NonRecordingSpan from the NoOpTracer
        self.assertFalse(my_function().is_recording())

        # configure tracing provider
        trace.set_tracer_provider(rustotel.TracerProvider(shutdown_on_exit=False))
        # call function again, we should now be getting a rustotel span
        span = my_function()
        self.assertIsInstance(span, rustotel.Span)
        self.assertEqual(span.name, "span")
        self.assertIsNotNone(span.end_time)  # ended by the decorator
