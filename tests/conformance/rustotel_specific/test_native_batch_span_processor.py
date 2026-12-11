# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""rustotel-specific conformance: the native BatchSpanProcessor + OTLP exporter pipeline.

Not an upstream file (upstream's BSP tests live in
``opentelemetry-sdk/tests/shared_internal/test_batch_processor.py`` and test
the Python threading implementation). These assert the contract rustotel
documents: batching to the OTLP sink, ``force_flush``/``shutdown`` semantics,
the producer is NEVER blocked (drop-and-count, oldest dropped first), env
configuration, and fork safety.
"""

import os
import time
import unittest
from unittest.mock import patch

import rustotel
from opentelemetry.sdk.environment_variables import (
    OTEL_BSP_EXPORT_TIMEOUT,
    OTEL_BSP_MAX_EXPORT_BATCH_SIZE,
    OTEL_BSP_MAX_QUEUE_SIZE,
    OTEL_BSP_SCHEDULE_DELAY,
)
from rustotel.export import NativeBatchSpanProcessor, OTLPSpanExporter

from conformance.sink import OtlpSink


def names(request):
    return [
        s.name
        for rs in request.decode().resource_spans
        for ss in rs.scope_spans
        for s in ss.spans
    ]


def all_names(sink):
    return [n for r in sink.requests for n in names(r)]


def provider_with(sink, **bsp):
    provider = rustotel.TracerProvider(shutdown_on_exit=False)
    processor = NativeBatchSpanProcessor(
        OTLPSpanExporter(endpoint=sink.traces_url), **bsp
    )
    provider.add_span_processor(processor)
    return provider, processor


class TestNativeBatchSpanProcessor(unittest.TestCase):
    def setUp(self):
        for key in list(os.environ):
            if key.startswith(("OTEL_BSP_", "OTEL_EXPORTER_OTLP")):
                patcher = patch.dict("os.environ")
                patcher.start()
                self.addCleanup(patcher.stop)
                del os.environ[key]

    def test_spans_are_batched_to_the_sink(self):
        with OtlpSink() as sink:
            provider, _ = provider_with(
                sink, max_queue_size=256, max_export_batch_size=10, schedule_delay_millis=10_000
            )
            tracer = provider.get_tracer("bsp")
            for i in range(25):
                with tracer.start_as_current_span(f"s{i}"):
                    pass
            self.assertTrue(provider.force_flush(5000))
            provider.shutdown()
            self.assertEqual(sorted(all_names(sink)), sorted(f"s{i}" for i in range(25)))
            self.assertTrue(all(len(names(r)) <= 10 for r in sink.requests))

    def test_schedule_delay_exports_without_flush(self):
        with OtlpSink() as sink:
            provider, _ = provider_with(sink, schedule_delay_millis=50)
            with provider.get_tracer("bsp").start_as_current_span("timer"):
                pass
            self.assertTrue(sink.wait_for(1, timeout=3))
            self.assertEqual(all_names(sink), ["timer"])
            provider.shutdown()

    def test_shutdown_flushes_and_later_spans_are_not_exported(self):
        with OtlpSink() as sink:
            provider, _ = provider_with(sink, schedule_delay_millis=60_000)
            tracer = provider.get_tracer("bsp")
            with tracer.start_as_current_span("before"):
                pass
            provider.shutdown()
            self.assertEqual(all_names(sink), ["before"])
            with tracer.start_as_current_span("after"):
                pass
            provider.force_flush(500)
            self.assertEqual(all_names(sink), ["before"])

    def test_producer_is_never_blocked_and_oldest_spans_are_dropped(self):
        # a slow collector (1s per request) and a tiny queue: starting spans
        # must stay fast, the overflow is dropped (oldest first) and counted.
        with OtlpSink(delay=1.0) as sink:
            provider, _ = provider_with(
                sink, max_queue_size=4, max_export_batch_size=2, schedule_delay_millis=10
            )
            tracer = provider.get_tracer("bsp")
            started = time.perf_counter()
            for i in range(300):
                with tracer.start_as_current_span(f"s{i}"):
                    pass
            elapsed = time.perf_counter() - started
            self.assertLess(elapsed, 0.5, "span creation must not wait for the exporter")
            stats = provider.stats()
            self.assertGreater(stats["dropped"], 0)
            provider.force_flush(10_000)
            provider.shutdown()
            exported = all_names(sink)
            self.assertLess(len(exported), 300)
            # the newest spans survive the overflow
            self.assertIn("s299", exported)

    def test_parameters_are_validated(self):
        for kwargs in (
            {"max_queue_size": 0},
            {"max_queue_size": -500},
            {"schedule_delay_millis": 0},
            {"schedule_delay_millis": -500},
            {"max_export_batch_size": 0},
            {"max_export_batch_size": -500},
            {"max_queue_size": 256, "max_export_batch_size": 512},
        ):
            with self.subTest(**kwargs):
                exporter = OTLPSpanExporter(endpoint="http://127.0.0.1:9")
                with self.assertRaises(ValueError):
                    NativeBatchSpanProcessor(exporter, **kwargs)

    def test_env_configuration_and_invalid_values_fall_back_to_defaults(self):
        # observable through the first export timing/size: size 3 batches
        with OtlpSink() as sink:
            with patch.dict(
                "os.environ",
                {
                    OTEL_BSP_MAX_QUEUE_SIZE: "100",
                    OTEL_BSP_SCHEDULE_DELAY: "10000",
                    OTEL_BSP_MAX_EXPORT_BATCH_SIZE: "3",
                    OTEL_BSP_EXPORT_TIMEOUT: "4000",
                },
            ):
                provider, _ = provider_with(sink)
            tracer = provider.get_tracer("bsp")
            for i in range(7):
                with tracer.start_as_current_span(f"s{i}"):
                    pass
            provider.force_flush(5000)
            provider.shutdown()
            self.assertEqual(len(all_names(sink)), 7)
            self.assertTrue(all(len(names(r)) <= 3 for r in sink.requests))

        with patch.dict(
            "os.environ",
            {
                OTEL_BSP_MAX_QUEUE_SIZE: "a",
                OTEL_BSP_SCHEDULE_DELAY: " ",
                OTEL_BSP_MAX_EXPORT_BATCH_SIZE: "One",
                OTEL_BSP_EXPORT_TIMEOUT: "@",
            },
        ):
            with self.assertLogs(level="WARNING"):
                processor = NativeBatchSpanProcessor(
                    OTLPSpanExporter(endpoint="http://127.0.0.1:9")
                )
            processor.shutdown()

    @unittest.skipUnless(hasattr(os, "fork"), "needs *nix")
    def test_fork_child_exports_its_own_spans_and_parent_keeps_working(self):
        with OtlpSink() as sink:
            provider, _ = provider_with(sink, schedule_delay_millis=60_000)
            tracer = provider.get_tracer("bsp")
            with tracer.start_as_current_span("parent-before-fork"):
                pass
            provider.force_flush(5000)

            pid = os.fork()
            if pid == 0:  # child
                code = 1
                try:
                    with tracer.start_as_current_span("child-span"):
                        pass
                    code = 0 if provider.force_flush(5000) else 2
                finally:
                    os._exit(code)
            _, status = os.waitpid(pid, 0)
            self.assertEqual(os.WEXITSTATUS(status), 0)

            with tracer.start_as_current_span("parent-after-fork"):
                pass
            provider.force_flush(5000)
            provider.shutdown()
            exported = all_names(sink)
            self.assertEqual(
                sorted(exported),
                ["child-span", "parent-after-fork", "parent-before-fork"],
            )
