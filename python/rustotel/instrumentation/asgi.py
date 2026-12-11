# Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
"""The ASGI middleware of ``opentelemetry.instrumentation.asgi`` over the rustotel tracer.

``OpenTelemetryMiddleware`` takes the stock constructor arguments and produces the stock spans
and metrics; the work per request happens in ``rustotel._native.AsgiCore``. Two situations are
served by the stock middleware instead, which is built from the same arguments on first use:
a tracer that is not a rustotel tracer, and a request whose ASGI scope has a shape the native
code does not model (a malformed ``server`` tuple, a scope that is not a ``dict``...).
"""

from __future__ import annotations

import logging
import typing
from typing import Any, Awaitable, Callable

from asgiref.compatibility import guarantee_single_callable
from opentelemetry import trace
from opentelemetry.instrumentation._semconv import (
    HTTP_DURATION_HISTOGRAM_BUCKETS_NEW,
    _get_schema_url,
    _OpenTelemetrySemanticConventionStability,
    _OpenTelemetryStabilitySignalType,
    _report_new,
    _report_old,
    _StabilityMode,
)
from opentelemetry.instrumentation.asgi import (
    ASGISetter,
    asgi_setter,
    collect_custom_headers_attributes,
    get_default_span_details,
    get_host_port_url_tuple,
    set_status_code,
)
from opentelemetry.instrumentation.asgi import OpenTelemetryMiddleware as _StockMiddleware
from opentelemetry.instrumentation.asgi.types import (
    ClientRequestHook,
    ClientResponseHook,
    ServerRequestHook,
)
from opentelemetry.instrumentation.asgi.version import __version__
from opentelemetry.metrics import get_meter
from opentelemetry.propagators.textmap import Getter
from opentelemetry.semconv._incubating.metrics.http_metrics import (
    create_http_server_active_requests,
    create_http_server_request_body_size,
    create_http_server_response_body_size,
)
from opentelemetry.semconv.metrics import MetricInstruments
from opentelemetry.semconv.metrics.http_metrics import HTTP_SERVER_REQUEST_DURATION
from opentelemetry.util.http import (
    OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SANITIZE_FIELDS,
    OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SERVER_REQUEST,
    OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SERVER_RESPONSE,
    ExcludeList,
    get_custom_headers,
)

from rustotel import _native

__all__ = [
    "ASGIGetter",
    "ASGISetter",
    "OpenTelemetryMiddleware",
    "asgi_getter",
    "asgi_setter",
    "collect_custom_headers_attributes",
    "collect_request_attributes",
    "get_default_span_details",
    "get_host_port_url_tuple",
    "set_status_code",
]

_logger = logging.getLogger(__name__)

#: The instrumentation scope of the produced spans and metrics: the stock one.
SCOPE_NAME = "opentelemetry.instrumentation.asgi"

ASGIGetter = _native.ASGIGetter
Getter.register(ASGIGetter)
asgi_getter = ASGIGetter()

_MODE_NAMES = {
    _StabilityMode.DEFAULT: "default",
    _StabilityMode.HTTP: "http",
    _StabilityMode.HTTP_DUP: "http/dup",
}


def collect_request_attributes(scope, sem_conv_opt_in_mode=_StabilityMode.DEFAULT):
    """The HTTP request attributes of an ASGI scope, as a dict to start a span with."""
    return _native.collect_request_attributes(scope, _MODE_NAMES[sem_conv_opt_in_mode])


def _resolve_tracer(tracer: Any) -> Any:
    """The rustotel tracer behind ``tracer``, or ``None`` when it is not one.

    A ``ProxyTracer`` (the global provider was not set when it was created) is looked through
    once its real tracer exists.
    """
    real = getattr(tracer, "_real_tracer", None)
    candidate = real if real is not None else tracer
    return candidate if isinstance(candidate, _native.Tracer) else None


def _instruments(meter: Any, mode: _StabilityMode) -> tuple[Any, ...]:
    """The instruments of the stock ``OpenTelemetryMiddleware.__init__``, in the order
    ``AsgiCore`` takes them."""
    old, new = _report_old(mode), _report_new(mode)
    return (
        meter.create_histogram(
            name=MetricInstruments.HTTP_SERVER_DURATION,
            unit="ms",
            description="Measures the duration of inbound HTTP requests.",
        )
        if old
        else None,
        meter.create_histogram(
            name=HTTP_SERVER_REQUEST_DURATION,
            description="Duration of HTTP server requests.",
            unit="s",
            explicit_bucket_boundaries_advisory=HTTP_DURATION_HISTOGRAM_BUCKETS_NEW,
        )
        if new
        else None,
        meter.create_histogram(
            name=MetricInstruments.HTTP_SERVER_RESPONSE_SIZE,
            unit="By",
            description="measures the size of HTTP response messages (compressed).",
        )
        if old
        else None,
        create_http_server_response_body_size(meter) if new else None,
        meter.create_histogram(
            name=MetricInstruments.HTTP_SERVER_REQUEST_SIZE,
            unit="By",
            description="Measures the size of HTTP request messages (compressed).",
        )
        if old
        else None,
        create_http_server_request_body_size(meter) if new else None,
        create_http_server_active_requests(meter),
    )


def _patterns(configured: list[str] | None, env_var: str) -> list[str] | None:
    return configured or get_custom_headers(env_var) or None


class OpenTelemetryMiddleware:
    """The ASGI application middleware.

    This class is an ASGI middleware that starts and annotates spans for any requests it is
    invoked with. The arguments are the stock ones:

    Args:
        app: The ASGI application callable to forward requests to.
        excluded_urls: Comma separated regexes (or an ``ExcludeList``) of URLs not to trace.
        default_span_details: Callback returning the span name and a dict of additional span
            attributes for a scope. Defaults to ``get_default_span_details``.
        server_request_hook: Called with the server span and the ASGI scope for every request.
        client_request_hook: Called with the ``receive`` span, the scope and the event.
        client_response_hook: Called with the ``send`` span, the scope and the event.
        tracer_provider: The tracer provider to use; the global one when omitted.
        meter_provider: The meter provider to use; the global one when omitted.
        exclude_spans: ``"receive"`` and/or ``"send"`` to not create those spans.
    """

    # the stock signature, kept as is
    def __init__(  # noqa: PLR0913
        self,
        app,
        excluded_urls: ExcludeList | str | None = None,
        default_span_details=None,
        server_request_hook: ServerRequestHook = None,
        client_request_hook: ClientRequestHook = None,
        client_response_hook: ClientResponseHook = None,
        tracer_provider=None,
        meter_provider=None,
        tracer=None,
        meter=None,
        http_capture_headers_server_request: list[str] | None = None,
        http_capture_headers_server_response: list[str] | None = None,
        http_capture_headers_sanitize_fields: list[str] | None = None,
        exclude_spans: list[typing.Literal["receive", "send"]] | None = None,
    ):
        _OpenTelemetrySemanticConventionStability._initialize()
        mode = _OpenTelemetrySemanticConventionStability._get_opentelemetry_stability_opt_in_mode(
            _OpenTelemetryStabilitySignalType.HTTP,
        )
        self.app = guarantee_single_callable(app)
        schema_url = _get_schema_url(mode)
        self.tracer = (
            trace.get_tracer(SCOPE_NAME, __version__, tracer_provider, schema_url=schema_url)
            if tracer is None
            else tracer
        )
        self.meter = (
            get_meter(SCOPE_NAME, __version__, meter_provider, schema_url=schema_url)
            if meter is None
            else meter
        )
        self._stock_kwargs = {
            "excluded_urls": excluded_urls,
            "default_span_details": default_span_details,
            "server_request_hook": server_request_hook,
            "client_request_hook": client_request_hook,
            "client_response_hook": client_response_hook,
            "tracer": self.tracer,
            "meter": self.meter,
            "http_capture_headers_server_request": http_capture_headers_server_request,
            "http_capture_headers_server_response": http_capture_headers_server_response,
            "http_capture_headers_sanitize_fields": http_capture_headers_sanitize_fields,
            "exclude_spans": exclude_spans,
        }
        self._stock: _StockMiddleware | None = None
        native_tracer = _resolve_tracer(self.tracer)
        if native_tracer is None:
            _logger.warning(
                "rustotel: the tracer %r is not a rustotel tracer; this middleware runs the "
                "stock opentelemetry.instrumentation.asgi code",
                type(self.tracer).__name__,
            )
            self._core = None
            return
        spans = exclude_spans or ()
        self._core = _native.AsgiCore(
            tracer=native_tracer,
            meter=self.meter,
            mode=_MODE_NAMES[mode],
            details=None if default_span_details is get_default_span_details else default_span_details,
            excluded_urls=excluded_urls,
            hooks=(server_request_hook, client_request_hook, client_response_hook),
            capture_request=_patterns(
                http_capture_headers_server_request,
                OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SERVER_REQUEST,
            ),
            capture_response=_patterns(
                http_capture_headers_server_response,
                OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SERVER_RESPONSE,
            ),
            capture_sanitize=list(
                http_capture_headers_sanitize_fields
                or get_custom_headers(OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SANITIZE_FIELDS)
            ),
            exclude_spans=("receive" in spans, "send" in spans),
            instruments=_instruments(self.meter, mode),
            getter=asgi_getter,
            setter=asgi_setter,
        )

    def _stock_middleware(self) -> _StockMiddleware:
        if self._stock is None:
            self._stock = _StockMiddleware(self.app, **self._stock_kwargs)
        return self._stock

    async def __call__(
        self,
        scope: typing.MutableMapping[str, Any],
        receive: Callable[[], Awaitable[typing.MutableMapping[str, Any]]],
        send: Callable[[typing.MutableMapping[str, Any]], Awaitable[None]],
    ) -> None:
        core = self._core
        if core is None:
            return await self._stock_middleware()(scope, receive, send)
        request = core.begin(scope, receive, send)
        if request is None:
            return await self.app(scope, receive, send)
        if request is NotImplemented:
            return await self._stock_middleware()(scope, receive, send)
        try:
            await self.app(scope, request.receive, request.send)
        except Exception as exc:
            request.record_exception(exc)
            raise
        finally:
            request.finish()
