"""`TracerProvider.stats()` exposes every counter of the native batch processors."""

import rustotel
from rustotel import export

COUNTED_SPANS = (
    "exported",
    "dropped",
    "failed",
    "discarded_at_fork",
    "in_flight",
    "queue_len",
)


def test_every_accepted_span_is_counted_once():
    provider = rustotel.TracerProvider(shutdown_on_exit=False)
    exporter = export.OTLPSpanExporter(endpoint="http://127.0.0.1:1/v1/traces", timeout=0.2)
    provider.add_span_processor(
        export.BatchSpanProcessor(exporter, max_queue_size=4, max_export_batch_size=2)
    )
    tracer = provider.get_tracer("t")
    for _ in range(10):
        tracer.start_span("s").end()

    stats = provider.stats()

    assert set(stats) == {*COUNTED_SPANS, "export_errors", "queue_high_water"}
    assert sum(stats[name] for name in COUNTED_SPANS) == 10
    provider.shutdown()
