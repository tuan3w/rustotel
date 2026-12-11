"""Rust-accelerated drop-in replacements of the OpenTelemetry ASGI, FastAPI and Starlette server
instrumentations (``opentelemetry-instrumentation-asgi/-fastapi/-starlette`` 0.66b3).

The spans, attributes, metrics and instrumentation scope (name and version) are the stock ones.
Use ``rustotel.instrumentation.fastapi.FastAPIInstrumentor`` / ``starlette.StarletteInstrumentor``
like the stock classes, or let ``OTEL_PYTHON_CONFIGURATOR=rustotel`` swap them in under
``opentelemetry-instrument`` (see :mod:`rustotel.instrumentation.hookup`).
"""
