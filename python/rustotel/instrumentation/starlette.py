# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
"""``opentelemetry.instrumentation.starlette`` over the rustotel tracer.

``StarletteInstrumentor`` has the stock public API. The server span is created by
:class:`rustotel.instrumentation.asgi.OpenTelemetryMiddleware`, added as the first user
middleware like the stock instrumentation does, and the route of a request (span name and
``http.route``) comes from an index over the app's routes.
"""

from __future__ import annotations

from typing import TYPE_CHECKING, Any, Collection
from weakref import WeakSet

from opentelemetry.instrumentation import starlette as _stock
from opentelemetry.instrumentation.asgi.types import (
    ClientRequestHook,
    ClientResponseHook,
    ServerRequestHook,
)
from opentelemetry.instrumentation.instrumentor import BaseInstrumentor
from opentelemetry.instrumentation.starlette.package import _instruments
from opentelemetry.instrumentation.starlette.version import __version__
from opentelemetry.metrics import MeterProvider, get_meter
from opentelemetry.trace import TracerProvider, get_tracer
from opentelemetry.util.http import get_excluded_urls
from starlette import applications
from starlette.routing import Mount, Route, WebSocketRoute

from rustotel import _native
from rustotel.instrumentation.asgi import OpenTelemetryMiddleware

if TYPE_CHECKING:
    from typing import TypedDict, Unpack

    class InstrumentKwargs(TypedDict, total=False):
        tracer_provider: TracerProvider
        meter_provider: MeterProvider
        server_request_hook: ServerRequestHook
        client_request_hook: ClientRequestHook
        client_response_hook: ClientResponseHook


__all__ = ["StarletteInstrumentor"]

#: The instrumentation scope of the produced spans and metrics: the stock one.
SCOPE_NAME = "opentelemetry.instrumentation.starlette"
_SCHEMA_URL = "https://opentelemetry.io/schemas/1.11.0"

_excluded_urls = get_excluded_urls("STARLETTE")

_details = _native.RouteDetails(
    "starlette",
    Route,
    [Route, WebSocketRoute, Mount],
    _stock._get_route_details,
    _stock._get_default_span_details,
)
_get_route_details = _details.route
_get_default_span_details = _details


class StarletteInstrumentor(BaseInstrumentor):
    """An instrumentor for Starlette.

    See `BaseInstrumentor`.
    """

    _original_starlette = None

    @staticmethod
    def instrument_app(
        app: applications.Starlette,
        server_request_hook: ServerRequestHook = None,
        client_request_hook: ClientRequestHook = None,
        client_response_hook: ClientResponseHook = None,
        meter_provider: MeterProvider | None = None,
        tracer_provider: TracerProvider | None = None,
    ):
        """Instrument an uninstrumented Starlette application.

        Args:
            app: The starlette ASGI application callable to forward requests to.
            server_request_hook: Called with the server span and the ASGI scope for every request.
            client_request_hook: Called with the ``receive`` span, the scope and the event.
            client_response_hook: Called with the ``send`` span, the scope and the event.
            meter_provider: The meter provider to use; the global one when omitted.
            tracer_provider: The tracer provider to use; the global one when omitted.
        """
        tracer = get_tracer(SCOPE_NAME, __version__, tracer_provider, schema_url=_SCHEMA_URL)
        meter = get_meter(SCOPE_NAME, __version__, meter_provider, schema_url=_SCHEMA_URL)
        if not getattr(app, "_is_instrumented_by_opentelemetry", False):
            app.add_middleware(
                OpenTelemetryMiddleware,
                excluded_urls=_excluded_urls,
                default_span_details=_get_default_span_details,
                server_request_hook=server_request_hook,
                client_request_hook=client_request_hook,
                client_response_hook=client_response_hook,
                # the tracer and meter carry the scope name and version of this instrumentation
                tracer=tracer,
                meter=meter,
            )
            app._is_instrumented_by_opentelemetry = True
            _InstrumentedStarlette._instrumented_starlette_apps.add(app)

    @staticmethod
    def uninstrument_app(app: applications.Starlette):
        app.user_middleware = [x for x in app.user_middleware if x.cls is not OpenTelemetryMiddleware]
        app.middleware_stack = app.build_middleware_stack()
        app._is_instrumented_by_opentelemetry = False

    def instrumentation_dependencies(self) -> Collection[str]:
        return _instruments

    def _instrument(self, **kwargs: Unpack[InstrumentKwargs]):
        self._original_starlette = applications.Starlette
        _InstrumentedStarlette._tracer_provider = kwargs.get("tracer_provider")
        _InstrumentedStarlette._server_request_hook = kwargs.get("server_request_hook")
        _InstrumentedStarlette._client_request_hook = kwargs.get("client_request_hook")
        _InstrumentedStarlette._client_response_hook = kwargs.get("client_response_hook")
        _InstrumentedStarlette._meter_provider = kwargs.get("meter_provider")

        applications.Starlette = _InstrumentedStarlette

    def _uninstrument(self, **kwargs: Any):
        """uninstrumenting all created apps by user"""
        for instance in _InstrumentedStarlette._instrumented_starlette_apps:
            self.uninstrument_app(instance)
        _InstrumentedStarlette._instrumented_starlette_apps.clear()
        applications.Starlette = self._original_starlette


class _InstrumentedStarlette(applications.Starlette):
    _tracer_provider: TracerProvider | None = None
    _meter_provider: MeterProvider | None = None
    _server_request_hook: ServerRequestHook = None
    _client_request_hook: ClientRequestHook = None
    _client_response_hook: ClientResponseHook = None
    _instrumented_starlette_apps: WeakSet[applications.Starlette] = WeakSet()

    def __init__(self, *args: Any, **kwargs: Any):
        super().__init__(*args, **kwargs)
        tracer = get_tracer(
            SCOPE_NAME,
            __version__,
            _InstrumentedStarlette._tracer_provider,
            schema_url=_SCHEMA_URL,
        )
        meter = get_meter(
            SCOPE_NAME,
            __version__,
            _InstrumentedStarlette._meter_provider,
            schema_url=_SCHEMA_URL,
        )
        self.add_middleware(
            OpenTelemetryMiddleware,
            excluded_urls=_excluded_urls,
            default_span_details=_get_default_span_details,
            server_request_hook=_InstrumentedStarlette._server_request_hook,
            client_request_hook=_InstrumentedStarlette._client_request_hook,
            client_response_hook=_InstrumentedStarlette._client_response_hook,
            tracer=tracer,
            meter=meter,
        )
        self._is_instrumented_by_opentelemetry = True
        _InstrumentedStarlette._instrumented_starlette_apps.add(self)
