"""Span processors and exporters.

Stock Python processors and exporters work unchanged on native spans. The OTLP/HTTP exporter and
the batch/simple processors around it are native: they never hold the GIL while exporting.

``OTLPSpanExporter`` is the native exporter *class*; it has no ``export()`` and only works inside
a native processor. ``BatchSpanProcessor`` and ``SimpleSpanProcessor`` are *functions*, not
classes: given a native exporter they return the native processor (``NativeProcessor``), given
any other exporter the stock Python processor. ``isinstance`` checks against them and
subclassing them are therefore not supported. ``NativeBatchSpanProcessor`` always returns the
native batch processor.
"""

from __future__ import annotations

from collections.abc import Mapping
from typing import Any

from opentelemetry.sdk.trace import SpanProcessor
from opentelemetry.sdk.trace.export import (
    ConsoleSpanExporter,
    SpanExporter,
    SpanExportResult,
)
from opentelemetry.sdk.trace.export import BatchSpanProcessor as _StockBatchSpanProcessor
from opentelemetry.sdk.trace.export import SimpleSpanProcessor as _StockSimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from rustotel import _native

OTLPSpanExporter = _native.OtlpExporter
NativeProcessor = _native.Processor

__all__ = [
    "BatchSpanProcessor",
    "ConsoleSpanExporter",
    "InMemorySpanExporter",
    "NativeBatchSpanProcessor",
    "NativeProcessor",
    "OTLPSpanExporter",
    "SimpleSpanProcessor",
    "SpanExporter",
    "SpanExportResult",
    "SpanProcessor",
    "native_otlp_processor",
]


def NativeBatchSpanProcessor(  # noqa: N802
    exporter: _native.OtlpExporter | None = None,
    max_queue_size: int | None = None,
    schedule_delay_millis: float | None = None,
    max_export_batch_size: int | None = None,
    export_timeout_millis: float | None = None,
) -> _native.Processor:
    """Native ``BatchSpanProcessor`` over a native exporter (default: ``OTLPSpanExporter()``
    from the environment). ``None`` options read ``OTEL_BSP_*``."""
    if exporter is None:
        exporter = OTLPSpanExporter()
    return _native.batch_processor(
        exporter,
        max_queue_size=max_queue_size,
        schedule_delay_millis=schedule_delay_millis,
        max_export_batch_size=max_export_batch_size,
        export_timeout_millis=export_timeout_millis,
    )


def native_otlp_processor(
    endpoint: str | None = None,
    headers: Mapping[str, str] | None = None,
    timeout: float | None = None,
    compression: Any = None,
    *,
    protocol: str | None = None,
    insecure: bool | None = None,
    max_request_size: int | None = None,
    max_queue_size: int | None = None,
    schedule_delay_millis: float | None = None,
    max_export_batch_size: int | None = None,
    export_timeout_millis: float | None = None,
) -> _native.Processor:
    """Native OTLP ``BatchSpanProcessor`` over HTTP/protobuf or gRPC (``protocol``, default
    ``OTEL_EXPORTER_OTLP_(TRACES_)PROTOCOL``); ``None`` options read ``OTEL_EXPORTER_OTLP_*`` and
    ``OTEL_BSP_*``. Unknown keyword arguments raise ``TypeError``; ``NotImplementedError`` means
    only the stock exporter can do what is asked (TLS). ``max_request_size`` is the HTTP
    exporter's request limit in bytes before compression (default 64 MiB, ``<= 0`` disables)."""
    exporter = OTLPSpanExporter(
        endpoint,
        headers=headers,
        timeout=timeout,
        compression=compression,
        protocol=protocol,
        insecure=insecure,
        max_request_size=max_request_size,
    )
    return NativeBatchSpanProcessor(
        exporter,
        max_queue_size=max_queue_size,
        schedule_delay_millis=schedule_delay_millis,
        max_export_batch_size=max_export_batch_size,
        export_timeout_millis=export_timeout_millis,
    )


def BatchSpanProcessor(  # noqa: N802
    span_exporter: SpanExporter | _native.OtlpExporter | None = None,
    max_queue_size: int | None = None,
    schedule_delay_millis: float | None = None,
    max_export_batch_size: int | None = None,
    export_timeout_millis: float | None = None,
    *,
    meter_provider: Any = None,
) -> _native.Processor | _StockBatchSpanProcessor:
    """Native processor for a native exporter (or none: the environment-configured OTLP one),
    the stock Python one for any other exporter.

    ``meter_provider`` only applies to the stock processor; the native one has no metrics."""
    if span_exporter is None or isinstance(span_exporter, OTLPSpanExporter):
        return NativeBatchSpanProcessor(
            span_exporter,
            max_queue_size,
            schedule_delay_millis,
            max_export_batch_size,
            export_timeout_millis,
        )
    return _StockBatchSpanProcessor(
        span_exporter,
        max_queue_size=max_queue_size,
        schedule_delay_millis=schedule_delay_millis,
        max_export_batch_size=max_export_batch_size,
        export_timeout_millis=export_timeout_millis,
        meter_provider=meter_provider,
    )


def SimpleSpanProcessor(  # noqa: N802
    span_exporter: SpanExporter | _native.OtlpExporter, *, meter_provider: Any = None
) -> _native.Processor | _StockSimpleSpanProcessor:
    """Native processor for a native exporter, the stock Python one otherwise.

    ``meter_provider`` only applies to the stock processor."""
    if isinstance(span_exporter, OTLPSpanExporter):
        return _native.simple_processor(span_exporter)
    return _StockSimpleSpanProcessor(span_exporter, meter_provider=meter_provider)
