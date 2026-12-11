"""Environment-driven setup: ``install()`` and the ``opentelemetry_tracer_provider`` entry point."""

from __future__ import annotations

import logging
import os
import threading
from typing import Any

from opentelemetry import trace as trace_api
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import SpanLimits, sampling
from opentelemetry.sdk.trace.id_generator import IdGenerator

from rustotel import _native, export
from rustotel.provider import TracerProvider

_logger = logging.getLogger(__name__)
_lock = threading.Lock()
_installed: TracerProvider | None = None

# the exporter names of the SDK's ``opentelemetry_traces_exporter`` entry points rustotel serves,
# and the OTLP protocol each stands for (``otlp`` follows the protocol environment)
_NATIVE_EXPORTERS = {
    "otlp": None,
    "otlp_proto_http": "http/protobuf",
    "otlp_proto_grpc": "grpc",
}
_NATIVE_PROTOCOLS = ("http/protobuf", "grpc")


def _traces_exporter_names() -> list[str]:
    names = os.environ.get("OTEL_TRACES_EXPORTER", "otlp")
    if not names or names.lower().strip() == "none":
        return []
    return [n.strip() for n in names.split(",")]


def _otlp_protocol() -> str:
    """The SDK's protocol for the ``otlp`` exporter name: gRPC unless the environment says
    otherwise."""
    return (
        os.environ.get("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL")
        or os.environ.get("OTEL_EXPORTER_OTLP_PROTOCOL")
        or "grpc"
    ).strip()


def _exporter_protocols(names: list[str]) -> set[str]:
    return {_NATIVE_EXPORTERS.get(name) or _otlp_protocol() for name in names}


def native_exporter_supported() -> bool:
    """True when the env asks for no exporter, or for the OTLP exporter over exactly one of the
    protocols rustotel serves natively (HTTP/protobuf, gRPC)."""
    names = _traces_exporter_names()
    if not names:
        return True
    if any(n not in _NATIVE_EXPORTERS for n in names):
        return False
    protocols = _exporter_protocols(names)
    return len(protocols) == 1 and protocols <= set(_NATIVE_PROTOCOLS)


def env_processor(strict: bool = True) -> _native.Processor | None:
    """The native OTLP BatchSpanProcessor the environment asks for, or ``None`` when it asks for
    no exporter.

    An environment that asks for anything else, or for what only the stock exporter does (TLS),
    raises ``RuntimeError`` when ``strict``, else logs a warning and returns ``None``."""
    names = _traces_exporter_names()
    if not names:
        return None
    if not native_exporter_supported():
        message = (
            "rustotel only exports traces natively over OTLP/HTTP protobuf or plaintext gRPC "
            f"(OTEL_TRACES_EXPORTER={','.join(names)!r}, protocol {_otlp_protocol()!r})"
        )
        if strict:
            raise RuntimeError(message)
        _logger.warning("%s: no span exporter attached", message)
        return None
    (protocol,) = _exporter_protocols(names)
    try:
        return export.native_otlp_processor(protocol=protocol)
    except NotImplementedError as error:
        message = f"rustotel cannot export this configuration natively: {error}"
        if strict:
            raise RuntimeError(message) from error
        _logger.warning("%s: no span exporter attached", message)
        return None


def _provider_with(processor: _native.Processor | None, **options: Any) -> TracerProvider:
    """A provider (``options`` are its constructor arguments) with ``processor`` attached.

    The processor is built first, so an invalid exporter configuration fails before the provider
    registers its ``atexit`` and fork hooks; it is shut down if the provider cannot be built."""
    try:
        provider = TracerProvider(**options)
    except BaseException:
        if processor is not None:
            processor.shutdown()
        raise
    if processor is not None:
        provider.add_span_processor(processor)
    return provider


def tracer_provider_factory() -> trace_api.TracerProvider:
    """Entry point ``opentelemetry_tracer_provider`` / ``rustotel``: an env-configured provider.

    Never raises, unlike the loader of the API that calls it: an invalid configuration is logged
    and yields a no-op provider instead of taking the application down."""
    try:
        return _provider_with(env_processor(strict=False))
    except Exception:  # pylint: disable=broad-exception-caught
        _logger.exception("rustotel: invalid tracing configuration, tracing is disabled")
        return trace_api.NoOpTracerProvider()


def install(
    *,
    resource: Resource | None = None,
    sampler: sampling.Sampler | None = None,
    id_generator: IdGenerator | None = None,
    span_limits: SpanLimits | None = None,
    exporter: bool = True,
    **otlp_overrides: Any,
) -> TracerProvider:
    """Create the env-configured provider, attach the native OTLP exporter and set it as the
    global tracer provider.

    Idempotent: a second call returns the already installed provider. ``otlp_overrides``
    (``endpoint``, ``headers``, ``timeout``, ``compression``, ``max_queue_size``, ...) override
    the environment; an unknown name raises ``TypeError``.

    The exporter is built and validated before the provider exists, and a provider that does not
    end up as the global one is shut down, so a failed call leaves no worker thread or exit hook
    behind. Raises ``RuntimeError`` when another ``TracerProvider`` is already the global one
    (OpenTelemetry allows setting it once): ``install`` never returns a provider that receives
    no spans. Call it before anything else sets a provider, or use ``rustotel.TracerProvider``
    directly."""
    if otlp_overrides and not exporter:
        raise TypeError(
            f"install(exporter=False) takes no OTLP options, got {sorted(otlp_overrides)}"
        )
    global _installed
    with _lock:
        if _installed is not None:
            return _installed
        processor = None
        if exporter:
            processor = (
                export.native_otlp_processor(**otlp_overrides)
                if otlp_overrides
                else env_processor()
            )
        provider = _provider_with(
            processor,
            sampler=sampler,
            resource=resource,
            id_generator=id_generator,
            span_limits=span_limits,
        )
        try:
            trace_api.set_tracer_provider(provider)
            current = trace_api.get_tracer_provider()
            if current is not provider:
                raise RuntimeError(
                    "rustotel.install(): another TracerProvider is already the global one "
                    f"({current!r}) and OpenTelemetry does not allow replacing it"
                )
        except BaseException:
            provider.shutdown()
            raise
        _installed = provider
        return provider
