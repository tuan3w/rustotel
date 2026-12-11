"""Hook-up of the rustotel instrumentors under ``opentelemetry-instrument``.

``opentelemetry-instrument`` loads instrumentors by entry point name: the ``fastapi`` and
``starlette`` entry points name ``opentelemetry.instrumentation.fastapi:FastAPIInstrumentor`` and
``opentelemetry.instrumentation.starlette:StarletteInstrumentor``, and the loader resolves them
with ``getattr`` on the module at load time. :func:`install_instrumentors` therefore points those
two module attributes at the rustotel classes, before the loader runs (the configurator runs
first). The stock distributions stay installed and unchanged: their dependency checks still
apply, nothing is disabled through the environment, and ``FastAPIInstrumentor`` imported from the
stock module afterwards (``FastAPIInstrumentor.instrument_app(app)`` in application code) is the
rustotel class too.

``RUSTOTEL_ASGI_INSTRUMENTATION=stock`` (or ``0``, ``false``, ``off``) keeps the stock classes.
"""

from __future__ import annotations

import importlib
import logging
import os

from opentelemetry import trace

_logger = logging.getLogger(__name__)

ENV_SWITCH = "RUSTOTEL_ASGI_INSTRUMENTATION"
_OFF = {"stock", "0", "false", "off", "no"}

#: stock module -> (rustotel module, class name)
_SWAPS = {
    "opentelemetry.instrumentation.fastapi": ("rustotel.instrumentation.fastapi", "FastAPIInstrumentor"),
    "opentelemetry.instrumentation.starlette": (
        "rustotel.instrumentation.starlette",
        "StarletteInstrumentor",
    ),
}


def enabled() -> bool:
    return os.environ.get(ENV_SWITCH, "").strip().lower() not in _OFF


def install_instrumentors() -> list[str]:
    """Swaps in the rustotel instrumentors; returns the names of the swapped modules.

    Does nothing when :data:`ENV_SWITCH` turns it off or when the global tracer provider is not a
    rustotel one (the instrumentors would only forward to the stock middleware then).
    """
    from rustotel.provider import TracerProvider

    if not enabled() or not isinstance(trace.get_tracer_provider(), TracerProvider):
        return []
    return swap_instrumentors()


def swap_instrumentors() -> list[str]:
    """Points the ``FastAPIInstrumentor`` and ``StarletteInstrumentor`` attributes of the stock
    modules at the rustotel classes; a framework that is not installed is skipped."""
    swapped = []
    for stock_name, (own_name, class_name) in _SWAPS.items():
        try:
            stock = importlib.import_module(stock_name)
            own = importlib.import_module(own_name)
        except ImportError as exc:
            _logger.debug("rustotel: %s is not swapped: %s", stock_name, exc)
            continue
        setattr(stock, class_name, getattr(own, class_name))
        swapped.append(stock_name)
        _logger.debug("rustotel: %s.%s is the rustotel instrumentor", stock_name, class_name)
    return swapped
