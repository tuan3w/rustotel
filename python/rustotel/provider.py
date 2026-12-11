# Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
"""``TracerProvider`` of ``opentelemetry/sdk/trace/__init__.py:1309-1500`` over ``_native``."""

from __future__ import annotations

import atexit
import logging
import os
import threading
import weakref
from collections.abc import Callable, Mapping
from typing import Any

from opentelemetry import trace as trace_api
from opentelemetry.sdk.environment_variables import OTEL_SDK_DISABLED
from opentelemetry.sdk.resources import Resource, _get_process_dependent_resource
from opentelemetry.sdk.trace import (
    SpanLimits,
    SpanProcessor,
    _default_tracer_configurator,
    _TracerConfig,
    sampling,
)
from opentelemetry.sdk.trace.id_generator import IdGenerator, RandomIdGenerator
from opentelemetry.sdk.util.instrumentation import InstrumentationScope
from opentelemetry.trace import NoOpTracer

from rustotel import _convert, _native, export

# the stock SDK's logger: the messages below are the stock provider's, so log filters written for
# the stock SDK keep working (rustotel's own messages use the module's `__name__`)
logger = logging.getLogger("opentelemetry.sdk.trace")


class TracerProvider(trace_api.TracerProvider):
    """The ``opentelemetry.trace.TracerProvider`` over native spans and tracers.

    Differences from ``opentelemetry.sdk.trace.TracerProvider``: it is not a subclass, so
    ``isinstance(provider, opentelemetry.sdk.trace.TracerProvider)`` is false and code that
    reaches into SDK internals (``_active_span_processor``) does not work with it; spans and
    tracers are native; Python ``SpanProcessor`` objects added with :meth:`add_span_processor`
    are called with the native span (``on_start``/``_on_ending``/``on_end``) after the native
    processors; ``span.attributes`` is a read-only snapshot taken at access, not a live view;
    ``meter_provider`` is accepted and ignored (the SDK-internal tracer metrics are not
    ported).
    """

    def __init__(
        self,
        sampler: sampling.Sampler | None = None,
        resource: Resource | None = None,
        shutdown_on_exit: bool = True,
        active_span_processor: SpanProcessor | None = None,
        id_generator: IdGenerator | None = None,
        span_limits: SpanLimits | None = None,
        *,
        meter_provider: Any = None,
        _tracer_configurator: Callable[[InstrumentationScope], _TracerConfig] | None = None,
    ) -> None:
        self.id_generator = RandomIdGenerator() if id_generator is None else id_generator
        self._resource = Resource.create({}) if resource is None else resource
        if not sampler:
            sampler = sampling._get_from_env_or_default()
        self.sampler = sampler
        self._span_limits = span_limits or SpanLimits()
        disabled = os.environ.get(OTEL_SDK_DISABLED, "")
        self._disabled = disabled.lower().strip() == "true"
        self._atexit_handler: Callable[[], None] | None = None
        self._meter_provider = meter_provider

        self._native = _native.Provider(
            self._resource.attributes,
            self._resource.schema_url,
            _convert.sampler_to_native(self.sampler),
            _convert.id_generator_to_native(self.id_generator),
            self._span_limits,
        )
        if active_span_processor is not None:
            self._native.add_python_processor(active_span_processor)

        if shutdown_on_exit:
            self._atexit_handler = atexit.register(self.shutdown)

        self._tracer_configurator = _tracer_configurator or _default_tracer_configurator
        self._tracers_lock = threading.Lock()
        self._tracers: dict[InstrumentationScope, _native.Tracer] = {}
        if hasattr(os, "register_at_fork"):
            weak_at_fork = weakref.WeakMethod(self._handle_fork)

            def _after_in_child() -> None:
                if at_fork := weak_at_fork():
                    at_fork()

            os.register_at_fork(after_in_child=_after_in_child)

    def _handle_fork(self) -> None:
        self._tracers_lock = threading.Lock()
        self._update_resource(_get_process_dependent_resource())

    def _set_tracer_configurator(
        self, *, tracer_configurator: Callable[[InstrumentationScope], _TracerConfig]
    ) -> None:
        self._tracer_configurator = tracer_configurator
        with self._tracers_lock:
            for scope, tracer in self._tracers.items():
                tracer._set_tracer_config(self._apply_tracer_configurator(scope))

    @property
    def resource(self) -> Resource:
        return self._resource

    def _update_resource(self, resource: Resource) -> None:
        with self._tracers_lock:
            self._resource = self._resource.merge(resource)
            self._native.update_resource(self._resource.attributes, self._resource.schema_url)
            for tracer in self._tracers.values():
                tracer._set_resource(self._resource)

    def _apply_tracer_configurator(
        self, instrumentation_scope: InstrumentationScope
    ) -> _TracerConfig:
        # like the stock provider: a failing configurator must not break tracing
        try:
            return self._tracer_configurator(instrumentation_scope)
        except Exception:  # pylint: disable=broad-exception-caught
            logger.exception(
                "Failed to create a Tracer Config for %s, using default Tracer config",
                instrumentation_scope,
            )
            return _TracerConfig.default()

    def get_tracer(
        self,
        instrumenting_module_name: str,
        instrumenting_library_version: str | None = None,
        schema_url: str | None = None,
        attributes: Mapping[str, Any] | None = None,
    ) -> trace_api.Tracer:
        if self._disabled:
            return NoOpTracer()
        if not instrumenting_module_name:  # Reject empty strings too.
            instrumenting_module_name = ""
            logger.error("get_tracer called with missing module name.")
        if instrumenting_library_version is None:
            instrumenting_library_version = ""

        instrumentation_scope = InstrumentationScope(
            instrumenting_module_name,
            instrumenting_library_version,
            schema_url,
            attributes,
        )

        with self._tracers_lock:
            if instrumentation_scope in self._tracers:
                return self._tracers[instrumentation_scope]

            tracer_config = self._apply_tracer_configurator(instrumentation_scope)
            tracer = self._native.tracer(
                scope=instrumentation_scope,
                resource=self._resource,
                config=tracer_config,
                sampler=self.sampler,
                id_generator=self.id_generator,
            )
            self._tracers[instrumentation_scope] = tracer

        return tracer

    def add_span_processor(self, span_processor: SpanProcessor | _native.Processor) -> None:
        """Registers a span processor; native processors (``rustotel.export``) run in Rust,
        anything else is a Python ``SpanProcessor`` called with the native span. Native
        processors are invoked before Python ones regardless of registration order."""
        if isinstance(span_processor, _native.Processor):
            self._native.add_native_processor(span_processor)
        else:
            self._native.add_python_processor(span_processor)

    def add_otlp_exporter(
        self,
        endpoint: str | None = None,
        headers: Mapping[str, str] | None = None,
        timeout: float | None = None,
        compression: Any = None,
        protocol: str | None = None,
        insecure: bool | None = None,
        *,
        max_queue_size: int | None = None,
        schedule_delay_millis: float | None = None,
        max_export_batch_size: int | None = None,
        export_timeout_millis: float | None = None,
    ) -> _native.Processor:
        """Attach a native OTLP BatchSpanProcessor over HTTP/protobuf or gRPC (``protocol``, default
        ``OTEL_EXPORTER_OTLP_(TRACES_)PROTOCOL``; env ``OTEL_EXPORTER_OTLP_*`` and
        ``OTEL_BSP_*`` unless overridden). Returns the processor. Unknown keyword arguments
        raise ``TypeError``; ``NotImplementedError`` means only the stock exporter can do what is
        asked (TLS)."""
        processor = export.native_otlp_processor(
            endpoint,
            headers,
            timeout,
            compression,
            protocol=protocol,
            insecure=insecure,
            max_queue_size=max_queue_size,
            schedule_delay_millis=schedule_delay_millis,
            max_export_batch_size=max_export_batch_size,
            export_timeout_millis=export_timeout_millis,
        )
        self.add_span_processor(processor)
        return processor

    def shutdown(self) -> None:
        """Shut down the span processors added to the tracer provider."""
        self._native.shutdown()
        if self._atexit_handler is not None:
            atexit.unregister(self._atexit_handler)
            self._atexit_handler = None

    def force_flush(self, timeout_millis: float = 30000) -> bool:
        """Flush the native processors, then the Python ones, within one shared deadline."""
        return self._native.force_flush(timeout_millis)

    def stats(self) -> dict[str, int]:
        """Counters of the native BatchSpanProcessors, summed. Every accepted span is in exactly
        one of ``exported``, ``dropped`` (evicted from a full queue), ``failed`` (lost to a
        failed export or the shutdown deadline), ``discarded_at_fork``, ``in_flight`` (being
        exported) and ``queue_len``. ``export_errors`` counts failed export calls and
        ``queue_high_water`` is the longest the queue has been (a maximum, not a sum)."""
        return self._native.stats()
