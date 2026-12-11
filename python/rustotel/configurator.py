# Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
"""``opentelemetry_configurator`` entry point ``rustotel`` (select it with
``OTEL_PYTHON_CONFIGURATOR=rustotel``; when it is merely the first configurator found, it
behaves exactly like the stock one).

``opentelemetry-instrument`` calls the configurator, which runs the stock
``_initialize_components`` (resource with ``telemetry.auto.version``, sampler / id-generator from
the environment, metrics, logs) but swaps ``_init_tracing`` for a function that builds a
``rustotel.TracerProvider`` with the native OTLP BatchSpanProcessor (HTTP/protobuf or plaintext
gRPC). Whenever the request cannot be honoured natively (another exporter, TLS, custom span
processors, tracer configurator, exporter args) it warns and runs the stock ``_init_tracing`` so
nothing is lost.
"""

from __future__ import annotations

import logging
import os
from collections.abc import Callable
from typing import Any

from opentelemetry.sdk import _configuration as sdk_configuration
from opentelemetry.sdk._configuration import _OTelSDKConfigurator
from opentelemetry.trace import set_tracer_provider

_logger = logging.getLogger(__name__)

# the SDK exporter names rustotel serves natively, and the OTLP protocol of each
_PROTOCOLS = {"otlp_proto_http": "http/protobuf", "otlp_proto_grpc": "grpc"}


def _make_init_tracing(stock_init_tracing: Callable[..., None]) -> Callable[..., None]:
    """An ``_init_tracing`` that builds a rustotel provider, or defers to the stock one."""

    def _init_tracing(
        exporters: dict[str, Any],
        id_generator: Any = None,
        sampler: Any = None,
        resource: Any = None,
        exporter_args_map: dict[Any, dict[str, Any]] | None = None,
        span_processors: Any = None,
        export_span_processor: Any = None,
        tracer_configurator: Any = None,
    ) -> None:
        # imported here: loading this entry point must not require the native module when the
        # configurator was not asked for (see ``RustotelConfigurator._configure``)
        from rustotel.export import BatchSpanProcessor, OTLPSpanExporter
        from rustotel.provider import TracerProvider

        def fallback(reason: str) -> None:
            _logger.warning(
                "rustotel: %s; falling back to the stock opentelemetry-sdk tracing setup",
                reason,
            )
            return stock_init_tracing(
                exporters,
                id_generator=id_generator,
                sampler=sampler,
                resource=resource,
                exporter_args_map=exporter_args_map,
                span_processors=span_processors,
                export_span_processor=export_span_processor,
                tracer_configurator=tracer_configurator,
            )

        if set(exporters) - set(_PROTOCOLS):
            return fallback(f"trace exporters {sorted(exporters)} are not natively supported")
        if len(exporters) > 1:
            return fallback(f"several OTLP trace exporters {sorted(exporters)} were requested")
        if span_processors or export_span_processor is not None or tracer_configurator is not None:
            return fallback(
                "custom span_processors/export_span_processor/tracer_configurator were requested"
            )
        if exporters and (exporter_args_map or {}).get(next(iter(exporters.values()))):
            return fallback("exporter arguments were requested")

        exporter = None
        if exporters:
            (name,) = exporters
            try:
                exporter = OTLPSpanExporter(protocol=_PROTOCOLS[name])
            except NotImplementedError as error:
                return fallback(str(error))

        provider = TracerProvider(id_generator=id_generator, sampler=sampler, resource=resource)
        set_tracer_provider(provider)
        if exporter is not None:
            provider.add_span_processor(BatchSpanProcessor(exporter))
        return None

    return _init_tracing


class RustotelConfigurator(_OTelSDKConfigurator):
    """The SDK configurator with its tracing step replaced by a rustotel provider."""

    def _configure(self, **kwargs: Any) -> None:
        if os.environ.get("OTEL_PYTHON_CONFIGURATOR") != "rustotel":
            # selected only because it is the first configurator found (entry point order):
            # installing rustotel must not change a stock setup, so behave like the SDK one
            super()._configure(**kwargs)
            return
        stock = sdk_configuration._init_tracing
        # the SDK calls the module attribute, so the swap is the only hook it offers
        sdk_configuration._init_tracing = _make_init_tracing(stock)  # ty: ignore[invalid-assignment]
        try:
            super()._configure(**kwargs)
        finally:
            sdk_configuration._init_tracing = stock
        # the loader of `opentelemetry-instrument` resolves the instrumentors after this returns;
        # a failure here must not take the tracing setup down with it: the stock instrumentors run
        try:
            from rustotel.instrumentation.hookup import install_instrumentors

            install_instrumentors()
        except Exception:
            _logger.warning(
                "rustotel: the ASGI instrumentors could not be installed; "
                "the stock instrumentation is used",
                exc_info=True,
            )
