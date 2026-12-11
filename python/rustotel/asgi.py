"""Opt-in ASGI wrapper that flushes the tracer provider when the server's lifespan shutdown completes.

uvicorn re-raises a handled SIGTERM after its graceful shutdown, so the process dies without running
``atexit`` and the batch processor's queued tail is lost (``docs/OPERATIONS.md``). The lifespan
shutdown *does* run first; this wrapper uses it to call ``force_flush`` on the global provider.
Works with any provider that has ``force_flush`` (rustotel's and the stock SDK's); never raises.
"""

from __future__ import annotations

import asyncio
import logging
from typing import Any

from opentelemetry import trace as trace_api

_logger = logging.getLogger(__name__)
_SHUTDOWN_DONE = frozenset({"lifespan.shutdown.complete", "lifespan.shutdown.failed"})


class FlushOnShutdown:
    """ASGI middleware: ``force_flush(timeout_millis)`` on the global tracer provider after the wrapped
    app has finished its own lifespan shutdown and before that completion reaches the server.
    Requests and websockets pass through untouched."""

    def __init__(self, app: Any, timeout_millis: float = 5000) -> None:
        self.app = app
        self.timeout_millis = timeout_millis

    def _flush(self) -> None:
        try:
            flush = getattr(trace_api.get_tracer_provider(), "force_flush", None)
            if flush is not None and flush(self.timeout_millis) is False:
                _logger.warning("tracer provider force_flush did not finish within %s ms", self.timeout_millis)
        except Exception:  # noqa: BLE001 - shutdown must never fail because of telemetry
            _logger.exception("tracer provider force_flush failed")

    async def __call__(self, scope: Any, receive: Any, send: Any) -> None:
        if scope["type"] != "lifespan":
            await self.app(scope, receive, send)
            return

        async def flushing_send(message: Any) -> None:
            if message["type"] in _SHUTDOWN_DONE:
                await asyncio.to_thread(self._flush)  # blocks on the exporter: keep the loop free
            await send(message)

        await self.app(scope, receive, flushing_send)


def flush_on_shutdown(app: Any, timeout_millis: float = 5000) -> FlushOnShutdown:
    """Wrap ``app`` so the tracer provider is flushed on lifespan shutdown; use the result as the served app."""
    return FlushOnShutdown(app, timeout_millis)
