# Portions derived from opentelemetry-python (Apache-2.0), modified: adapted to rustotel.
"""uvicorn entry point.

PARITY_MODE=auto      started via `opentelemetry-instrument python fastapi_server.py` (nothing instrumented here)
PARITY_MODE=explicit  PARITY_SIDE=stock|rustotel builds the provider and FastAPIInstrumentor.instrument_app itself
PARITY_MODE=plain     no OpenTelemetry at all
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

mode = os.environ.get("PARITY_MODE", "auto")
if mode == "explicit":
    from opentelemetry import trace

    if os.environ["PARITY_SIDE"] == "stock":
        from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
        from opentelemetry.sdk.trace import TracerProvider
        from opentelemetry.sdk.trace.export import BatchSpanProcessor

        provider = TracerProvider()
        provider.add_span_processor(BatchSpanProcessor(OTLPSpanExporter()))
    else:
        import rustotel

        provider = rustotel.TracerProvider()
        provider.add_otlp_exporter()
    trace.set_tracer_provider(provider)

import uvicorn  # noqa: E402
from fastapi_app import app  # noqa: E402

if mode == "explicit":
    from opentelemetry.instrumentation.fastapi import FastAPIInstrumentor

    FastAPIInstrumentor.instrument_app(app, tracer_provider=provider)

if __name__ == "__main__":
    from opentelemetry import trace as _t

    print("PROVIDER", type(_t.get_tracer_provider()).__module__.split(".")[0], flush=True)
    uvicorn.run(
        app,
        fd=int(os.environ["PARITY_FD"]),
        log_level="warning",
        access_log=False,
        loop=os.environ.get("PARITY_LOOP", "auto"),
        workers=1,
    )
