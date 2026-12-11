# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""rustotel-specific conformance: the native BatchSpanProcessor under concurrency and fork.

Not an upstream file. Producers on several threads, a flusher in a loop and a shutdown racing
both must neither deadlock nor lose count of a span: every span that was started is exported,
dropped or still queued, and what the collector received is exactly what was counted as exported.
"""

import os
import threading
import time
import unittest
from unittest.mock import patch

from conformance.sink import OtlpSink

from .test_native_batch_span_processor import all_names, provider_with

PRODUCERS = 4
SPANS_PER_PRODUCER = 2_000
JOIN_TIMEOUT = 60


def produce(tracer, thread_id, count):
    for i in range(count):
        tracer.start_span(f"t{thread_id}-{i}").end()


def run_threads(targets):
    threads = [threading.Thread(target=target, daemon=True) for target in targets]
    for thread in threads:
        thread.start()
    return threads


def join_all(test, threads):
    for thread in threads:
        thread.join(JOIN_TIMEOUT)
        test.assertFalse(thread.is_alive(), "thread still running: deadlock in the processor")


class TestNativeBatchStress(unittest.TestCase):
    def setUp(self):
        patcher = patch.dict("os.environ")
        patcher.start()
        self.addCleanup(patcher.stop)
        for key in list(os.environ):
            if key.startswith(("OTEL_BSP_", "OTEL_EXPORTER_OTLP")):
                del os.environ[key]

    def test_every_span_is_exported_dropped_or_queued_under_concurrent_flushes(self):
        with OtlpSink() as sink:
            provider, _ = provider_with(
                sink, max_queue_size=2048, max_export_batch_size=512, schedule_delay_millis=20
            )
            tracer = provider.get_tracer("stress")
            producing = threading.Event()
            producing.set()
            flushes = []

            def flush_in_a_loop():
                while producing.is_set():
                    flushes.append(provider.force_flush(10_000))

            flusher = run_threads([flush_in_a_loop])
            producers = run_threads(
                [lambda n=n: produce(tracer, n, SPANS_PER_PRODUCER) for n in range(PRODUCERS)]
            )
            join_all(self, producers)
            producing.clear()
            join_all(self, flusher)
            self.assertTrue(provider.force_flush(30_000))

            created = PRODUCERS * SPANS_PER_PRODUCER
            stats = provider.stats()
            self.assertEqual(stats["queue_len"], 0)
            self.assertEqual(stats["export_errors"], 0)
            self.assertEqual(
                stats["exported"] + stats["dropped"] + stats["queue_len"],
                created,
                f"accounting is off: {stats}",
            )
            received = all_names(sink)
            self.assertEqual(len(received), stats["exported"])
            self.assertEqual(len(set(received)), len(received), "a span was exported twice")
            self.assertTrue(flushes and all(flushes), "a concurrent force_flush reported failure")
            provider.shutdown()

    def test_shutdown_racing_producers_and_flushers_does_not_deadlock(self):
        for iteration in range(10):
            with self.subTest(iteration=iteration), OtlpSink(delay=0.01 * (iteration % 3)) as sink:
                provider, _ = provider_with(
                    sink, max_queue_size=64, max_export_batch_size=16, schedule_delay_millis=5
                )
                tracer = provider.get_tracer("race")
                stop = threading.Event()

                def produce_until_stopped(thread_id):
                    i = 0
                    while not stop.is_set():
                        tracer.start_span(f"p{thread_id}-{i}").end()
                        i += 1

                def flush_until_stopped():
                    while not stop.is_set():
                        provider.force_flush(200)

                threads = run_threads(
                    [lambda n=n: produce_until_stopped(n) for n in range(3)]
                    + [flush_until_stopped, flush_until_stopped]
                )
                time.sleep(0.05)
                started = time.monotonic()
                provider.shutdown()
                self.assertLess(time.monotonic() - started, 10, "shutdown did not return")
                stop.set()
                join_all(self, threads)
                received = all_names(sink)
                self.assertEqual(len(set(received)), len(received), "a span was exported twice")
                self.assertEqual(len(received), provider.stats()["exported"])

    def test_fork_during_an_in_flight_export_child_exports_its_own_spans(self):
        # The collector holds every request for 1.5 s: the fork lands while the parent's export
        # is checked out by the worker. The child must still get a working exporter.
        with OtlpSink(delay=1.5) as sink:
            provider, _ = provider_with(sink, schedule_delay_millis=60_000)
            tracer = provider.get_tracer("fork")
            tracer.start_span("parent-before-fork").end()
            parent_flush = []
            flusher = run_threads([lambda: parent_flush.append(provider.force_flush(30_000))])
            self.assertTrue(sink.wait_for(1, timeout=10), "the export never reached the collector")

            pid = os.fork()
            if pid == 0:  # child
                code = 1
                try:
                    tracer.start_span("child-span").end()
                    flushed = provider.force_flush(30_000)
                    stats = provider.stats()
                    code = 0 if flushed and stats["exported"] >= 1 and stats["queue_len"] == 0 else 2
                finally:
                    os._exit(code)
            _, status = os.waitpid(pid, 0)
            self.assertEqual(os.WEXITSTATUS(status), 0, "the child could not export its span")

            join_all(self, flusher)
            self.assertEqual(parent_flush, [True])
            tracer.start_span("parent-after-fork").end()
            self.assertTrue(provider.force_flush(30_000))
            provider.shutdown()
            self.assertEqual(
                sorted(all_names(sink)),
                ["child-span", "parent-after-fork", "parent-before-fork"],
            )


if __name__ == "__main__":
    unittest.main()
