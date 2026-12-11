# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""Drive rustotel's native OTLP exporter the only way it can be driven: through a processor.

``rustotel.export.OTLPSpanExporter`` is an opaque native object (no ``export()``
/ ``shutdown()`` in Python): it is consumed by a native ``BatchSpanProcessor``
or ``SimpleSpanProcessor``. The upstream exporter tests call
``exporter.export(spans) -> SpanExportResult`` directly; ``Pipeline.export``
is the equivalent: it ends spans through a rustotel provider whose only
processor is a native batch processor over the exporter, flushes, and reports
the result from the processor's counters (``exported`` / ``export_errors``).
"""

from __future__ import annotations

import rustotel
from opentelemetry.sdk.trace import sampling
from opentelemetry.sdk.trace.export import SpanExportResult
from rustotel.export import NativeBatchSpanProcessor, OTLPSpanExporter


class Pipeline:
    def __init__(self, shared_processor=None, **exporter_kwargs):
        self.provider = rustotel.TracerProvider(
            sampler=sampling.ALWAYS_ON, shutdown_on_exit=False
        )
        if shared_processor is None:
            self.exporter = OTLPSpanExporter(**exporter_kwargs)
            self.processor = NativeBatchSpanProcessor(
                self.exporter,
                schedule_delay_millis=3_600_000,
                max_export_batch_size=512,
            )
        else:
            self.processor = shared_processor
        self.provider.add_span_processor(self.processor)
        self.tracer = self.provider.get_tracer(__name__)

    def make_span(self, name: str = "abc"):
        span = self.tracer.start_span(name)
        span.end()
        return span

    def export(self, spans: int = 1, timeout_millis: float = 30000) -> SpanExportResult:
        """End ``spans`` spans, flush, return SUCCESS iff the exporter delivered them."""
        before = self.processor.stats()
        for i in range(spans):
            self.make_span(f"abc{i}" if spans > 1 else "abc")
        self.processor.force_flush(timeout_millis)
        after = self.processor.stats()
        if after["export_errors"] > before["export_errors"]:
            return SpanExportResult.FAILURE
        if after["exported"] >= before["exported"] + spans:
            return SpanExportResult.SUCCESS
        return SpanExportResult.FAILURE

    def shutdown(self) -> None:
        self.processor.shutdown()
