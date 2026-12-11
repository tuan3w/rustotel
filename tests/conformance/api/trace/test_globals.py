# Copyright The OpenTelemetry Authors
# SPDX-License-Identifier: Apache-2.0
# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""``use_span`` / ``get_current_span`` as instrumentations use them, on rustotel spans.

Upstream drives ``use_span`` with a hand written ``SpanTest(NonRecordingSpan)``
that records ``end``/``set_status``/``record_exception`` calls. Here the span
is a real rustotel span and the same behaviour is observed on its data.
"""

import unittest

from opentelemetry import context, trace
from opentelemetry.trace.status import StatusCode

from conformance.support import new_tracer


class TestTracer(unittest.TestCase):
    def setUp(self):
        self.tracer = new_tracer()

    def test_get_current_span(self):
        """A rustotel span attached to the context is retrievable via
        get_current_span (identity preserved)."""
        self.assertEqual(trace.get_current_span(), trace.INVALID_SPAN)
        span = self.tracer.start_span("current")
        ctx = trace.set_span_in_context(span)
        token = context.attach(ctx)
        try:
            self.assertIs(trace.get_current_span(), span)
        finally:
            context.detach(token)
        self.assertEqual(trace.get_current_span(), trace.INVALID_SPAN)


class TestUseTracer(unittest.TestCase):
    def setUp(self):
        self.tracer = new_tracer()

    def test_use_span(self):
        self.assertEqual(trace.get_current_span(), trace.INVALID_SPAN)
        span = self.tracer.start_span("s")
        with trace.use_span(span):
            self.assertIs(trace.get_current_span(), span)
        self.assertEqual(trace.get_current_span(), trace.INVALID_SPAN)

    def test_use_span_end_on_exit(self):
        test_span = self.tracer.start_span("s")

        with trace.use_span(test_span):
            pass
        self.assertTrue(test_span.is_recording())
        self.assertIsNone(test_span.end_time)

        with trace.use_span(test_span, end_on_exit=True):
            pass
        self.assertFalse(test_span.is_recording())
        self.assertIsNotNone(test_span.end_time)

    def test_use_span_exception(self):
        class TestUseSpanException(Exception):
            pass

        test_span = self.tracer.start_span("s")
        exception = TestUseSpanException("test exception")
        with self.assertRaises(TestUseSpanException):
            with trace.use_span(test_span):
                raise exception

        (event,) = test_span.events
        self.assertEqual(event.name, "exception")
        self.assertEqual(
            event.attributes["exception.type"],
            f"{TestUseSpanException.__module__}.{TestUseSpanException.__qualname__}",
        )
        self.assertEqual(event.attributes["exception.message"], "test exception")

    def test_use_span_set_status(self):
        class TestUseSpanException(Exception):
            pass

        test_span = self.tracer.start_span("s")
        with self.assertRaises(TestUseSpanException):
            with trace.use_span(test_span):
                raise TestUseSpanException("test error")

        self.assertEqual(test_span.status.status_code, StatusCode.ERROR)
        self.assertEqual(
            test_span.status.description,
            "TestUseSpanException: test error",
        )

    def test_use_span_base_exceptions(self):
        base_exception_classes = [
            BaseException,
            GeneratorExit,
            SystemExit,
            KeyboardInterrupt,
        ]

        for exc_cls in base_exception_classes:
            with self.subTest(exc=exc_cls.__name__):
                test_span = self.tracer.start_span("s")

                with self.assertRaises(exc_cls):
                    with trace.use_span(test_span):
                        raise exc_cls()

                self.assertEqual(
                    test_span.status.status_code,
                    StatusCode.UNSET,
                )
                self.assertIsNone(test_span.status.description)
                self.assertEqual(test_span.events, ())
