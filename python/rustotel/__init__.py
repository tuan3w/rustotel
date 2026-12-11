"""rustotel: the opentelemetry-sdk trace pipeline in Rust behind the standard opentelemetry-api."""

try:
    from rustotel import _native
except ImportError as exc:  # pragma: no cover - exercised only without the native build
    raise ImportError(
        "rustotel: the native extension module 'rustotel._native' is missing or incompatible "
        f"with this interpreter ({exc}). Build it (maturin develop / cargo build -p rustotel-py) "
        "or use the stock opentelemetry-sdk TracerProvider instead."
    ) from exc

import atexit as _atexit  # noqa: E402
import os as _os  # noqa: E402

from opentelemetry import trace as _trace_api  # noqa: E402
from opentelemetry.sdk.trace import SpanLimits  # noqa: E402

from rustotel._install import install  # noqa: E402
from rustotel.asgi import FlushOnShutdown, flush_on_shutdown  # noqa: E402
from rustotel.export import BatchSpanProcessor, OTLPSpanExporter, SimpleSpanProcessor  # noqa: E402
from rustotel.provider import TracerProvider  # noqa: E402

Span = _native.Span
Tracer = _native.Tracer
# the native classes implement the API interfaces without inheriting from them
_trace_api.Span.register(Span)
_trace_api.Tracer.register(Tracer)

# registered first => runs last at exit: diagnostics of the core stop using `logging` only after
# every provider's atexit shutdown ran
_atexit.register(_native._mark_shutdown)
if hasattr(_os, "register_at_fork"):
    # reseed the id generators and restart the batch workers in a forked child
    _os.register_at_fork(after_in_child=_native.after_fork_child)

__version__: str = _native.__version__
__all__ = [
    "BatchSpanProcessor",
    "FlushOnShutdown",
    "OTLPSpanExporter",
    "SimpleSpanProcessor",
    "Span",
    "SpanLimits",
    "Tracer",
    "TracerProvider",
    "flush_on_shutdown",
    "install",
    "__version__",
]
