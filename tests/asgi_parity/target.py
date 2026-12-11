# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: adapted to rustotel.
"""Which implementation a process exercises: ``RUSTOTEL_ASGI_TARGET=stock|rustotel``.

``stock`` is the upstream ``opentelemetry-instrumentation-{asgi,fastapi,starlette}`` on the stock
SDK: it is the oracle. ``rustotel`` is ``rustotel.instrumentation`` on ``rustotel.TracerProvider``.
The driver and the apps import everything implementation-specific from here.
"""

import os
from importlib import import_module
from typing import Any

TARGET = os.environ.get("RUSTOTEL_ASGI_TARGET", "rustotel")
if TARGET not in ("stock", "rustotel"):
    raise RuntimeError(f"RUSTOTEL_ASGI_TARGET must be 'stock' or 'rustotel', got {TARGET!r}")

PACKAGE = "opentelemetry.instrumentation" if TARGET == "stock" else "rustotel.instrumentation"


def asgi() -> Any:
    return import_module(f"{PACKAGE}.asgi")


def fastapi() -> Any:
    return import_module(f"{PACKAGE}.fastapi")


def starlette() -> Any:
    return import_module(f"{PACKAGE}.starlette")


def make_tracer_provider(**kwargs: Any) -> Any:
    """A provider of the target SDK exporting to the OTLP/HTTP endpoint of the environment."""
    if TARGET == "stock":
        from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
        from opentelemetry.sdk.trace import TracerProvider
        from opentelemetry.sdk.trace.export import BatchSpanProcessor

        provider = TracerProvider(shutdown_on_exit=False, **kwargs)
        provider.add_span_processor(BatchSpanProcessor(OTLPSpanExporter()))
        return provider
    import rustotel

    provider = rustotel.TracerProvider(shutdown_on_exit=False, **kwargs)
    provider.add_otlp_exporter()
    return provider
