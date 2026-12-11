# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
"""``opentelemetry.instrumentation.fastapi`` over the rustotel tracer.

``FastAPIInstrumentor`` has the stock public API and patches FastAPI at the stock points
(``fastapi.FastAPI`` for ``instrument()``, ``build_middleware_stack`` for ``instrument_app``).
The server span is created by :class:`rustotel.instrumentation.asgi.OpenTelemetryMiddleware`; the
route of a request (span name and ``http.route``) comes from an index over the app's routes
instead of asking every route (see ``rustotel._native.RouteDetails``).
"""

from __future__ import annotations

import functools
import logging
import types
from typing import Any, Collection, Literal
from weakref import WeakSet as _WeakSet

import fastapi
from opentelemetry.instrumentation import fastapi as _stock
from opentelemetry.instrumentation._semconv import (
    _get_schema_url,
    _OpenTelemetrySemanticConventionStability,
    _OpenTelemetryStabilitySignalType,
    _StabilityMode,
)
from opentelemetry.instrumentation.asgi.types import (
    ClientRequestHook,
    ClientResponseHook,
    ServerRequestHook,
)
from opentelemetry.instrumentation.fastapi.package import _instruments
from opentelemetry.instrumentation.fastapi.version import __version__
from opentelemetry.instrumentation.instrumentor import BaseInstrumentor
from opentelemetry.metrics import MeterProvider, get_meter
from opentelemetry.trace import TracerProvider, get_current_span, get_tracer
from opentelemetry.trace.status import Status, StatusCode
from opentelemetry.util.http import get_excluded_urls, parse_excluded_urls
from starlette.applications import Starlette
from starlette.background import BackgroundTask
from starlette.middleware.errors import ServerErrorMiddleware
from starlette.routing import Mount, Route, WebSocketRoute
from starlette.types import ASGIApp, Receive, Scope, Send

from rustotel import _native
from rustotel.instrumentation.asgi import OpenTelemetryMiddleware

__all__ = ["FastAPIInstrumentor"]

#: The instrumentation scope of the produced spans and metrics: the stock one.
SCOPE_NAME = "opentelemetry.instrumentation.fastapi"

_excluded_urls_from_env = get_excluded_urls("FASTAPI")
_logger = logging.getLogger(__name__)

_ROUTE_CLASSES = [Route, WebSocketRoute, Mount, fastapi.routing.APIRoute]
if hasattr(fastapi.routing, "APIWebSocketRoute"):
    _ROUTE_CLASSES.append(fastapi.routing.APIWebSocketRoute)

_details = _native.RouteDetails(
    "fastapi",
    Route,
    _ROUTE_CLASSES,
    _stock._get_route_details,
    _stock._get_default_span_details,
)
_get_route_details = _details.route
_get_default_span_details = _details


class FastAPIInstrumentor(BaseInstrumentor):
    """An instrumentor for FastAPI

    See `BaseInstrumentor`
    """

    _original_fastapi = None

    @staticmethod
    def instrument_app(
        app: fastapi.FastAPI,
        server_request_hook: ServerRequestHook = None,
        client_request_hook: ClientRequestHook = None,
        client_response_hook: ClientResponseHook = None,
        tracer_provider: TracerProvider | None = None,
        meter_provider: MeterProvider | None = None,
        excluded_urls: str | None = None,
        http_capture_headers_server_request: list[str] | None = None,
        http_capture_headers_server_response: list[str] | None = None,
        http_capture_headers_sanitize_fields: list[str] | None = None,
        exclude_spans: list[Literal["receive", "send"]] | None = None,
    ):  # noqa: PLR0913
        """Instrument an uninstrumented FastAPI application.

        Args:
            app: The fastapi ASGI application callable to forward requests to.
            server_request_hook: Called with the server span and the ASGI scope for every request.
            client_request_hook: Called with the ``receive`` span, the scope and the event.
            client_response_hook: Called with the ``send`` span, the scope and the event.
            tracer_provider: The tracer provider to use; the global one when omitted.
            meter_provider: The meter provider to use; the global one when omitted.
            excluded_urls: Comma delimited string of regexes of URLs that are not traced.
            http_capture_headers_server_request: Request headers to capture.
            http_capture_headers_server_response: Response headers to capture.
            http_capture_headers_sanitize_fields: Headers whose values are redacted.
            exclude_spans: ``"receive"`` and/or ``"send"`` to not create those spans.
        """
        if not hasattr(app, "_is_instrumented_by_opentelemetry"):
            app._is_instrumented_by_opentelemetry = False

        if getattr(app, "_is_instrumented_by_opentelemetry", False):
            _logger.warning("Attempting to instrument FastAPI app while already instrumented")
            return
        _OpenTelemetrySemanticConventionStability._initialize()
        sem_conv_opt_in_mode = (
            _OpenTelemetrySemanticConventionStability._get_opentelemetry_stability_opt_in_mode(
                _OpenTelemetryStabilitySignalType.HTTP,
            )
        )
        parsed_excluded_urls = (
            _excluded_urls_from_env if excluded_urls is None else parse_excluded_urls(excluded_urls)
        )
        schema_url = _get_schema_url(sem_conv_opt_in_mode)
        tracer = get_tracer(SCOPE_NAME, __version__, tracer_provider, schema_url=schema_url)
        meter = get_meter(SCOPE_NAME, __version__, meter_provider, schema_url=schema_url)
        original_build_middleware_stack = app.build_middleware_stack

        def build_middleware_stack(self: Starlette) -> ASGIApp:
            # Define an additional middleware for exception handling
            # Normally, `opentelemetry.trace.use_span` covers the recording of
            # exceptions into the active span, but `OpenTelemetryMiddleware`
            # ends the span too early before the exception can be recorded.
            class ExceptionHandlerMiddleware:
                def __init__(self, app):
                    self.app = app

                async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
                    try:
                        await self.app(scope, receive, send)
                    except Exception as exc:
                        span = get_current_span()
                        if span.is_recording():
                            span.record_exception(exc)
                            span.set_status(
                                Status(
                                    status_code=StatusCode.ERROR,
                                    description=f"{type(exc).__name__}: {exc}",
                                )
                            )
                        raise

            # The stock stack: `ServerErrorMiddleware` -> [user middlewares] ->
            # `ExceptionMiddleware`. The user middlewares are moved under an
            # `ExceptionHandlerMiddleware` and the whole stack under the OpenTelemetry
            # middleware, so an active span exists for every error and exception handler.
            inner_server_error_middleware: ServerErrorMiddleware = (  # type: ignore
                original_build_middleware_stack()
            )

            if not isinstance(inner_server_error_middleware, ServerErrorMiddleware):
                _logger.error(
                    "Skipping FastAPI instrumentation due to unexpected middleware stack: "
                    "expected %s, got %s",
                    ServerErrorMiddleware.__name__,
                    type(inner_server_error_middleware),
                )
                return inner_server_error_middleware

            error_middleware = ServerErrorMiddleware(
                app=ExceptionHandlerMiddleware(inner_server_error_middleware.app),
                handler=inner_server_error_middleware.handler,
                debug=inner_server_error_middleware.debug,
            )
            otel_middleware = OpenTelemetryMiddleware(
                error_middleware,
                excluded_urls=parsed_excluded_urls,
                default_span_details=_get_default_span_details,
                server_request_hook=server_request_hook,
                client_request_hook=client_request_hook,
                client_response_hook=client_response_hook,
                # the tracer and meter carry the scope name and version of this instrumentation
                tracer=tracer,
                meter=meter,
                http_capture_headers_server_request=http_capture_headers_server_request,
                http_capture_headers_server_response=http_capture_headers_server_response,
                http_capture_headers_sanitize_fields=http_capture_headers_sanitize_fields,
                exclude_spans=exclude_spans,
            )
            # an exception raised by the OpenTelemetry middleware itself must not reach the user
            return ServerErrorMiddleware(app=otel_middleware)

        app._original_build_middleware_stack = original_build_middleware_stack
        app.build_middleware_stack = types.MethodType(
            functools.wraps(app.build_middleware_stack)(build_middleware_stack),
            app,
        )

        if not hasattr(BackgroundTask, "_otel_original_call"):
            original_background_task_call = BackgroundTask.__call__
            BackgroundTask._otel_original_call = original_background_task_call

            async def traced_call(self):
                span_name = (
                    f"BackgroundTask {getattr(self.func, '__name__', self.func.__class__.__name__)}"
                )
                with tracer.start_as_current_span(span_name):
                    return await original_background_task_call(self)

            BackgroundTask.__call__ = traced_call

        app._is_instrumented_by_opentelemetry = True
        if app not in _InstrumentedFastAPI._instrumented_fastapi_apps:
            _InstrumentedFastAPI._instrumented_fastapi_apps.add(app)

    @staticmethod
    def uninstrument_app(app: fastapi.FastAPI):
        original_build_middleware_stack = getattr(app, "_original_build_middleware_stack", None)
        if original_build_middleware_stack:
            app.build_middleware_stack = original_build_middleware_stack
            del app._original_build_middleware_stack
        app.middleware_stack = app.build_middleware_stack()

        if hasattr(BackgroundTask, "_otel_original_call"):
            BackgroundTask.__call__ = BackgroundTask._otel_original_call
            del BackgroundTask._otel_original_call

        app._is_instrumented_by_opentelemetry = False

        # discard: the app may already have been garbage collected from the weak set
        _InstrumentedFastAPI._instrumented_fastapi_apps.discard(app)

    def instrumentation_dependencies(self) -> Collection[str]:
        return _instruments

    def _instrument(self, **kwargs: Any):
        self._original_fastapi = fastapi.FastAPI
        _InstrumentedFastAPI._instrument_kwargs = kwargs
        fastapi.FastAPI = _InstrumentedFastAPI

    def _uninstrument(self, **kwargs):
        # a copy: uninstrumenting an app changes the set
        for instance in list(_InstrumentedFastAPI._instrumented_fastapi_apps):
            self.uninstrument_app(instance)
        _InstrumentedFastAPI._instrumented_fastapi_apps.clear()
        fastapi.FastAPI = self._original_fastapi


class _InstrumentedFastAPI(fastapi.FastAPI):
    _instrument_kwargs: dict[str, Any] = {}

    # weak references: tracking an app must not keep it alive
    _instrumented_fastapi_apps: _WeakSet[fastapi.FastAPI] = _WeakSet()
    _sem_conv_opt_in_mode = _StabilityMode.DEFAULT

    def __init__(self, *args: Any, **kwargs: Any):
        super().__init__(*args, **kwargs)
        FastAPIInstrumentor.instrument_app(self, **_InstrumentedFastAPI._instrument_kwargs)
        _InstrumentedFastAPI._instrumented_fastapi_apps.add(self)
