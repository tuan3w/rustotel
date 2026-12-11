# ASGI, FastAPI and Starlette instrumentation


`rustotel.instrumentation.{asgi,fastapi,starlette}` replace the stock
`opentelemetry-instrumentation-asgi/-fastapi/-starlette` 0.66b3 (`porting/asgi.md`). The spans,
their attributes and events, the child `http send`/`http receive` spans, the HTTP server metrics
and the instrumentation scope (`opentelemetry.instrumentation.fastapi`, version `0.66b3`) are the
stock ones: the parity battery (`tests/asgi_parity`) runs the same app through both and compares
the exported OTLP and the metric data points. They work with the rustotel SDK; with any other
tracer they forward to the stock middleware with a warning.

Under `opentelemetry-instrument` nothing changes in the command (production shape):

```
export OTEL_PYTHON_CONFIGURATOR=rustotel      # the configurator also swaps the instrumentors
opentelemetry-instrument uvicorn app:app      # the `uvicorn` script, not `python -m uvicorn`
```

| variable | effect |
|---|---|
| `OTEL_PYTHON_CONFIGURATOR=rustotel` | rustotel provider **and** the rustotel `FastAPIInstrumentor`/`StarletteInstrumentor` behind the stock `fastapi`/`starlette` entry points |
| `RUSTOTEL_ASGI_INSTRUMENTATION=stock` | keep the stock instrumentors (also `0`, `false`, `off`, `no`) |
| `OTEL_SEMCONV_STABILITY_OPT_IN` (`http`, `http/dup`) | stock semantics for old/new/both attribute names and metrics |
| `OTEL_PYTHON_FASTAPI_EXCLUDED_URLS`, `OTEL_PYTHON_STARLETTE_EXCLUDED_URLS`, `OTEL_PYTHON_EXCLUDED_URLS` | comma separated regexes, stock semantics (literal patterns are matched natively) |
| `OTEL_INSTRUMENTATION_HTTP_CAPTURE_HEADERS_SERVER_REQUEST`, `..._SERVER_RESPONSE`, `..._SANITIZE_FIELDS` | header capture and redaction, stock semantics |
| `OTEL_PYTHON_INSTRUMENTATION_HTTP_CAPTURE_ALL_METHODS` | non-standard methods are not `_OTHER` |
| `OTEL_PYTHON_DISABLED_INSTRUMENTATIONS`, `OTEL_PYTHON_CONFIGURATOR` | unchanged: the stock loader decides which instrumentors run |

Manual use has the stock signature:
`rustotel.instrumentation.fastapi.FastAPIInstrumentor.instrument_app(app, server_request_hook=..., client_request_hook=..., client_response_hook=..., tracer_provider=..., meter_provider=..., excluded_urls=..., http_capture_headers_server_request=..., http_capture_headers_server_response=..., http_capture_headers_sanitize_fields=..., exclude_spans=[...])`,
and `FastAPIInstrumentor().instrument()` / `StarletteInstrumentor().instrument()` patch the
framework class like the stock ones.

Behaviour kept on purpose (the contract of the stock instrumentation): the server span ends when the response
completes, so attributes a middleware sets after `await self.app(...)` do not reach it (same as
stock; `tests/asgi_parity` apps include the `LateAttributesMiddleware` shape); `X-Trace-Id`
middlewares see the server span through `trace.get_current_span()`. Differences from the stock
instrumentation, all listed with their reasons in `porting/asgi.md`: the route of a request is
found through an index over the route prefixes instead of asking every route (same answer, 2 us
instead of 214 us with about 630 routes); a scope the native code does not model (for example a
`server` tuple of the wrong types) is served by the stock middleware; the `send` event spans are
recorded without a Python span object unless a Python span processor, a Python sampler or a
`client_response_hook` could observe them.
