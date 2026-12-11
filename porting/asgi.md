# ASGI / FastAPI / Starlette server instrumentation: porting notes

Oracle: `opentelemetry-python-contrib` tag `v0.66b3` (`39c8e192ff768e5d6d09406ded6a9ba4b079f06c`;
`opentelemetry-instrumentation-asgi`, `-fastapi`, `-starlette` and `opentelemetry-util-http`,
identical to the installed 0.66b3 packages), plus `opentelemetry-instrumentation`
(`_semconv.py`, `utils.py`) of the same release. Function names are cited instead of line
numbers: the line numbers of a release rot, the names do not. Status: ported / partial / not-ported.

## Layout

| path | role |
|---|---|
| `crates/rustotel-http/` | pure Rust (`#![forbid(unsafe_code)]`, no dependencies): everything that is not Python-object access. Attribute derivation from plain structs, method sanitising, URL/host/port derivation, status mapping, span names, header-capture and excluded-URL matching, the route-prefix index, metric attribute selection. 85 unit tests + 21 golden tests whose data (`tests/golden/*.tsv`) `tests/golden/gen.py` generates by running the stock Python functions |
| `crates/rustotel-py/src/asgi/` | the PyO3 glue: `start.rs` (`__call__` up to the call of the application), `wrappers.rs` + `awaitable.rs` (`receive`/`send`), `request.rs` (the `finally` block), `routes.rs` + `details.rs` (route naming), `metrics.rs`, `status.rs`, `capture.rs` + `matcher.rs` + `exclude.rs` (regex lists), `scope.rs` (typed scope reads), `getter.rs` (`ASGIGetter`), `api.rs` (API objects, context access), `hooks.rs`, `config.rs`, `compat.rs` |
| `python/rustotel/instrumentation/{asgi,fastapi,starlette}.py` | the stock public API (`OpenTelemetryMiddleware`, `FastAPIInstrumentor`, `StarletteInstrumentor`, `_InstrumentedFastAPI`, ...), a thin shell over `rustotel._native.AsgiCore` |
| `python/rustotel/instrumentation/hookup.py` | the hook-up under `opentelemetry-instrument` |
| `tests/asgi_conformance/` | the upstream tests ported (`INVENTORY.md`: every upstream test with its status) |
| `tests/asgi_parity/` | the parity battery: the same apps through stock and ours, OTLP and metrics compared; `mutants/` the mutation runner and its 27 mutants |
| `tests/asgi_native/` | differential tests of the native request attributes and route index against the stock functions, hook-up tests |
| `bench/asgi_bench.py`, `bench/asgi_bench_app.py` | the benchmark of this document |

## What was kept on purpose (the contract of the stock instrumentation)

* **Span shape.** Name, kind, status, all attributes in the stock insertion order (old, new and
  dual semantic-convention modes), exception events, links, the child `http send` /
  `http receive` internal spans (`exclude_spans` honoured), parent/child structure and the
  instrumentation scope. The scope name and version are the stock ones
  (`opentelemetry.instrumentation.fastapi|starlette|asgi`, version read from the installed stock
  package, `0.66b3`) and the schema URL follows `_get_schema_url`: a backend sees the same OTLP.
* **The server span ends when the response completes** (the last `http.response.body` without
  `more_body`, or the trailers), not when the application returns. Attributes a middleware sets
  after `await self.app(...)` (the `LateAttributesMiddleware` shape) therefore do not reach
  the exported span, exactly as with the stock code. Nothing here changes that; an explicit env
  switch would be needed to (none exists).
* `trace.get_current_span()` inside the request is the server span; attributes set on it during the
  request (`enduser.id`, `app.*`) are exported; `ResponseTraceIdMiddleware` sees its trace id.
* HTTP server metrics through the metrics API with the stock instruments, names, units, bucket
  advisories and attributes (`http.server.duration`, `.response.size`, `.request.size`,
  `.active_requests`, and the new-convention `http.server.request.duration`, `...body.size`).
  With a no-op meter or a proxy meter whose provider is not set yet nothing is computed (nothing
  could be exported); the check is repeated per request, so a provider set later is picked up.

## Table

| Python | Rust / Python item | status | deviation + why |
|---|---|---|---|
| `asgi.OpenTelemetryMiddleware.__init__` | `asgi.py::OpenTelemetryMiddleware.__init__` + `config.rs::AsgiCore::new` | ported | every stock argument is accepted. Instruments are created by Python exactly like stock (`create_http_server_*`, explicit bucket advisory) and handed to Rust. The tracer must be a rustotel tracer (a `ProxyTracer` is looked through); otherwise the middleware logs a warning and forwards every request to the stock middleware built from the same arguments |
| `asgi.OpenTelemetryMiddleware.__call__` | `asgi.py::__call__` + `start.rs::begin` + `request.rs::finish` | ported | one `core.begin(scope, receive, send)` call replaces the Python body up to `self.app(...)`; `request.finish()` is the `finally` block. Disabled instrumentation (`is_http_instrumentation_enabled`), other scope types and excluded URLs call the application directly. A scope the native code does not model (not exactly a `dict`, so `UserDict` and subclasses with their own lookups, `server`/`client` of the wrong shape, non-bytes headers, ...) returns `NotImplemented` and the stock middleware serves that request |
| `asgi.collect_request_attributes`, `get_host_port_url_tuple`, `_set_http_*` (`_semconv`) | `rustotel-http::request`, `semconv`, `compat.rs::collect_request_attributes` | ported | same keys, values and order for the three modes. Quirks reproduced on purpose: `server.address` is `host:port`; `http.url` is built from the first `host` header and only in old/dual mode; the query is redacted by `redact_query_string` (native, `url.query` carries the redacted text), then `urllib.parse.unquote`d; empty strings and port 0 skipped. `redact_url` stays Python and runs only for URLs the native predicate cannot clear (`@` in the authority, a redacted parameter name or `%` in the query) |
| `asgi.ASGIGetter`, `asgi_getter` | `getter.rs::AsgiGetter` | ported | compares header names as bytes first and decodes only the matching values (stock decodes every key and value per lookup) |
| `asgi.ASGISetter`, `asgi_setter`, `get_global_response_propagator` | stock objects reused; `wrappers.rs::inject_response_headers` | ported | injection into every response message, like stock |
| `asgi.set_status_code`, `_set_status`, `http_status_to_status_code` | `rustotel-http::status`, `status.rs` | ported | the status is resolved once per message and applied to the server span, the `send` span and the metric attributes |
| `asgi.get_default_span_details` | `rustotel-http::span_name`, `details.rs` | ported | |
| `asgi._get_otel_receive` | `wrappers.rs::ReceiveProxy`, `awaitable.rs::Traced` | ported | a pyclass instead of a closure; its awaitable implements `send`/`throw`/`close` over the application's own and runs the `receive` event span around it (current while it waits, ended with it) |
| `asgi._get_otel_send`, `_set_send_span`, `_set_server_span` | `wrappers.rs::SendProxy`, `awaitable.rs` | ported | the `send` event span is recorded in one step without a Python span object when nothing in Python could observe it (no `client_response_hook`, Python span processor, Python sampler or id generator); otherwise a regular span. The server span ends when the stock condition holds (`rustotel-http::response`), after the awaited `send` returned; `expecting_trailers` is only set while the `send` span records, as in stock |
| hooks (`failsafe`) | `hooks.rs::call_hook` | ported | an `Exception` from a hook is recorded on the span, a `BaseException` propagates |
| `util.http.ExcludeList`, `get_excluded_urls`, `parse_excluded_urls` | `exclude.rs`, `rustotel-http::exclude` | ported | literal patterns (and `.*` prefix/suffix) are matched natively; any other pattern list is compiled with `re.compile("|".join(patterns))` and called, like stock |
| `util.http.SanitizeValue`, header capture, `normalise_*_header_name` | `capture.rs`, `matcher.rs`, `rustotel-http::headers` | ported | same rule: simple lists natively, anything else (and names that are not plain ASCII) through `re` with `IGNORECASE`, compiled once; an invalid pattern raises at construction like stock |
| `util.http.sanitize_method`, `detect_synthetic_user_agent`, `normalize_user_agent` | `rustotel-http::method`, `user_agent` | ported | `OTEL_PYTHON_INSTRUMENTATION_HTTP_CAPTURE_ALL_METHODS` is read per request like stock |
| `util.http.redact_query_string`, `PARAMS_TO_REDACT` (0.66b3) | `rustotel-http::redact` | ported | native. The percent-decoded name is matched case sensitively against the seven names, only the value becomes `REDACTED` (the name stays as sent), every other field stays byte for byte; `collect_request_attributes` runs it before the `unquote` of `http.url` and writes the redacted text as `url.query`. `redact_url` stays Python and uses the installed list, the native predicate carries the same seven names |
| `util.http._parse_url_query` | none | not-ported | the port never parses the route template with `urlparse`; 0.66b3 only turns the `ValueError` of that call into empty strings |
| `_OpenTelemetrySemanticConventionStability` | stock class used in `asgi.py`; mode mirrored in `rustotel-http::semconv` | ported | |
| `fastapi.FastAPIInstrumentor` (`instrument_app`, `uninstrument_app`, `_instrument`, `_uninstrument`), `_InstrumentedFastAPI`, `build_middleware_stack` patch, `BackgroundTask` tracing | `fastapi.py` | ported | the same monkey-patching points, the same `ExceptionHandlerMiddleware` / `ServerErrorMiddleware` stack, same `_is_instrumented_by_opentelemetry` bookkeeping |
| `fastapi._get_route_details`, `_get_default_span_details`, `_flatten_routes` | `details.rs::RouteDetails`, `routes.rs`, `rustotel-http::route` | partial | see "Route naming" |
| `starlette.StarletteInstrumentor`, `_InstrumentedStarlette`, `_get_route_details`, `_get_default_span_details` | `starlette.py`, same Rust | ported | as stock the Starlette span name uses the method unsanitised |

## Design decisions

### Hook-up under `opentelemetry-instrument`

`opentelemetry/instrumentation/auto_instrumentation/_load.py::_load_instrumentors` loops over the
`opentelemetry_instrumentor` entry points by **name** and calls `distro.load_instrumentor(ep)`, i.e.
`ep.load()`: it resolves `opentelemetry.instrumentation.fastapi:FastAPIInstrumentor` with `getattr`
at that moment. Options considered:

1. disable the stock names in `OTEL_PYTHON_DISABLED_INSTRUMENTATIONS` and register our own: the
   skip is by entry point *name*, so ours (same name) is skipped too; a different name would
   need the user's `OTEL_PYTHON_DISABLED_INSTRUMENTATIONS` edited and breaks `disabled` lists
   that already contain `fastapi`;
2. shadow with same-named entry points: the loader then loads both;
3. instrument from the configurator: it runs before the loader, but the dependency checks
   (`get_dist_dependency_conflicts`) would be bypassed;
4. **chosen**: `RustotelConfigurator` (runs before the loader) rebinds the two module attributes
   `FastAPIInstrumentor` / `StarletteInstrumentor` of the stock modules to the rustotel classes
   (`hookup.install_instrumentors`). The stock entry points, the dependency checks, the
   disabled list and `BaseInstrumentor` singleton semantics all keep working; application code that
   imports the stock `FastAPIInstrumentor` and calls `instrument_app` gets ours too. Only done when
   the global tracer provider is a rustotel one; `RUSTOTEL_ASGI_INSTRUMENTATION=stock` turns it off.
   Tested with `tests/asgi_native/test_hookup.py` and the uvicorn scenarios of the battery, which
   start the real `opentelemetry-instrument uvicorn` script (not `python -m uvicorn`: with click
   instrumentation that makes every request a child of one span).

### Route naming: an index, not `scope['route']` after routing

The stock `_get_route_details` calls `route.matches(scope)` on every top-level route, before
the application's own router does the same scan. Measured on this machine with about 630 routes:
**214 us per request** for the stock function against **2.2 us** for ours (`/tmp` script in the
history of this branch; `bench/asgi_bench.py` scenario `routes_large` shows it end to end).

Naming the span after routing from `scope['route']` is what Starlette >= 1.7 ships natively
(`starlette/middleware/opentelemetry.py`, `routing.py`), what FastAPI master does
(`fastapi/telemetry/_api.py`), Sentry (`integrations/fastapi.py`), Scout (`async_/starlette.py`) and
dd-trace-py (`starlette/patch.py`); `NOTES.md` of the research has the citations. It was
rejected here because it is **not the same answer**: the stock function takes the first full match
or, failing that, the *last* partial one over all routes, names a mounted app by the mount's
path (`scope['route']` of a mount is the inner route, relative to the mount, and is unset for `Host`
and for Starlette 1.3 `Route`), and knows the name when the span starts, which samplers, Python
span processors and the app's own middlewares see. The resource names a backend derives from them would change.

What is done instead: the routes are indexed by the literal prefix of their `path_format`
(`rustotel-http::route::RouteIndex`: exact paths in a hash map, parameterised ones by the distinct
prefix lengths, routes of unknown class always candidates), the candidates are asked in their
original order and the stock decision (first full, else last partial) is applied to them. Plain
`Route`/`APIRoute`/`WebSocketRoute`/`APIWebSocketRoute` with Starlette's built-in convertors are
matched with their `path_regex` directly (their `matches` is a regex match and a method check;
a convertor that can fail on a regex-checked text is not in the list), everything else through
its own `matches`. Not indexed (the stock function runs): apps whose routes expose
`effective_route_contexts` (FastAPI >= 0.137 nested routers) and any scope with a non-empty
`root_path` (every route is then a candidate). The index is rebuilt when `app.routes` changes
(different list, length or items), checked per request with one C-level `list ==` against a snapshot.
`tests/asgi_native/test_route_index.py` compares the result with the stock function on 50
generated route sets x 400 requests, with `root_path`, with routes added after the first request,
with a route class that has its own `matches`, and with several partial matches.

### Regular expressions

`OTEL_PYTHON_*_EXCLUDED_URLS` and the header patterns are Python `re` patterns. There is no regex
engine in the workspace and none was added. A list of *simple* patterns (optional leading `.*`,
literal ASCII, optional trailing `.*`; `rustotel-http` module docs) is matched natively (substring
search or full match, ASCII case folding); any other list is compiled once with `re` exactly like the
stock `"|".join(...)` and called. Names that are not plain ASCII are always matched by `re`
(`IGNORECASE` folds Unicode). `tests/golden` and `asgi_parity` cover both paths.

### Contexts and the span object

* `attach`/`detach`/`get_current` go to the `ContextVar` of the stock `ContextVarsRuntimeContext`
  directly when `opentelemetry.context._RUNTIME_CONTEXT` still is that object (checked per call),
  else through the API functions. It is the same C function the stock `attach` calls
  (`ContextVar.set`), so the pre-3.12 `PyContextVar_Set` hazard of python/cpython#148891 that
  dd-trace-py works around (`src/native/contextvar.rs`) is the one the stock SDK has too; nothing
  new is introduced. A failed `reset` falls back to the API `detach`, which logs like stock.
* A child span keeps its native parent *span* instead of building the Python `SpanContext` of it
  (`context.rs::ParentObject`): `child.parent is parent.get_span_context()` still holds, the
  object is built when somebody asks.
* The `send` event spans: see the table. Python span processors, Python samplers/id generators or a
  `client_response_hook` make the regular path run, so every stock extension point still sees a real
  span object. The conformance tests (which use the Python `SimpleSpanProcessor`) run that path,
  the parity battery (native `BatchSpanProcessor`) the other.

## Test environment

`tests/asgi_requirements.txt` is the complete, pinned dependency set of the three ASGI suites (FastAPI,
Starlette, uvicorn, httpx, anyio, asgiref and the exporter packages at the versions of a production FastAPI application;
`opentelemetry-instrumentation-{asgi,fastapi,starlette}`, `opentelemetry-distro` (it provides the SDK configurator that
`opentelemetry-instrument` needs) and `opentelemetry-test-utils` at `0.66b3`, all from PyPI). The CI job `python-asgi`
installs exactly that file on Python 3.12 and runs, after building the extension into `python/rustotel/`:

```
python -m pip install --only-binary=:all: -r tests/asgi_requirements.txt
RUSTOTEL_ASGI_TARGET=stock python -m pytest tests/asgi_conformance          # the oracle: stock instrumentation
PYTHONPATH=python python -m pytest tests/asgi_conformance tests/asgi_native
cd tests && ASGI_PARITY_CPUSET= python -m pytest asgi_parity                # stock vs rustotel
```

`ASGI_PARITY_CPUSET` is `14-19` by default (the battery pins its subprocesses); it is empty on a CI runner.
The same commands were run in a clean `uv venv --python 3.12` containing only that file before it was committed
(that run found four missing pins: `websockets`, `httptools`, the `opentelemetry-exporter-otlp` meta package and
`opentelemetry-distro`). The mutation runner (`tests/asgi_parity/mutants/run_mutants.py`) is not part of CI: it
builds the extension once per mutant.

## Parity and tests

* `tests/asgi_conformance`: **193 upstream tests, 192 ported with their names, 1 n.a.** (upstream
  skips it itself); `INVENTORY.md`. 265 pass, 8 are upstream's own `SkipTest`s; the same run
  against the stock instrumentation (`RUSTOTEL_ASGI_TARGET=stock`) gives 265 + 8.
  Twelve bodies were retargeted (reasons in `INVENTORY.md`).
* `tests/asgi_parity`: 61 in-process scenarios and 4 real-uvicorn scenarios, 8245 requests per side
  (stock SDK + stock instrumentation vs rustotel SDK + ours, OTLP decoded from a local sink,
  metrics from an in-memory reader). **No differences left.** The only one the battery found
  (an exemplar on `http.server.active_requests` because the counter was incremented with the span
  already current) was fixed. The scenarios cover 3 semantic-convention modes, 5 app kinds
  (Starlette, FastAPI, both with the middleware order of a production application, and an app with about 630 routes),
  header capture and sanitising, literal and regex excluded URLs, `exclude_spans`, hooks
  (including a raising one), all-methods, double instrumentation, uninstrument cycles, sampler off.
  Logger names differ by construction (`rustotel.instrumentation.*` instead of
  `opentelemetry.instrumentation.*`) and the normaliser treats them as equal; stack traces are
  compared by presence and last line, durations only by count and bucket bounds.
* `tests/asgi_parity/mutants`: 27 mutants (wrong status class in both directions, excluded URL still
  traced, no sanitising, `exclude_spans` ignored or swapped, wrong metric keys, active requests not
  decremented, span not ended, hook not called, early end on the first chunk, missing redaction
  (of the URL, of the query before it is unquoted, of an `X-Amz-*` name), credentials kept,
  exception not recorded, `http.route` missing, wrong histogram unit, no response size, no `http.target` in the metric, dropped send-span status, trailers ignored, suppression
  ignored, late attributes reaching the span, first instead of last partial route, scheme forced).
  Result: see "Mutation result".

## Differences and unsupported options

No stock option is unsupported. Behaviour that is not identical, with the reason:

| difference | why |
|---|---|
| a request whose scope has a shape the native code does not model is served by the stock middleware | stock defines the behaviour of such input; identical by construction, slower |
| a tracer that is not a rustotel tracer: stock middleware, with a warning | the native path needs the native tracer |
| FastAPI >= 0.137 nested routes (`effective_route_contexts`) and requests with a `root_path`: stock route scan | exactness over speed; the production application this was modelled on runs FastAPI 0.135.2 |
| the `send` event span has no Python object unless something could observe it | unobservable otherwise; Python processors/samplers/hooks switch it back |
| a route replaced in `app.routes` by an object that is `==` to it (same path, endpoint, methods) is not noticed | the index is validated with `list ==` against a snapshot (identity first, then `Route.__eq__`); equal routes have the same name. Any other replacement, insertion or removal rebuilds the index |
| warnings are logged under `rustotel.instrumentation.<name>` | module names |
| `OTEL_PYTHON_ASGI_EXCLUDE_SPANS`, `error.type` on uncaught exceptions | these exist only on contrib 0.67 and later (see below), not in 0.66b3 |

## Prior art (what was read, what was adopted)

Read at pinned commits (`/tmp/asgi-research/NOTES.md` has every `path:line`): dd-trace-py
`948ddcee`, logfire `d71a024f`, sentry-python `9df98db5`, elastic-apm `860a057b`, scout_apm
`7afd12a4`, contrib `main` `0637f1da`, Starlette `3b1f01ec`, FastAPI `91a97072`.

* Adopted: no per-message work beyond what the stock span shape requires (dd, Sentry, Starlette
  native and FastAPI native wrap only `send`, or add no message spans; here the spans are kept for
  parity but recorded without Python objects), one batched `set_attributes` instead of a loop
  (contrib `main`, FastAPI native), header values looked up by bytes key (Scout `core/web_requests.py`
  is the only one that does; stock decodes every header per lookup), early outs before any
  allocation (exclusion, disabled instrumentation, no-op meter), the route tree handled once per
  app and not per request (dd-trace-py `middleware.py`: a flag set once endpoints were collected).
* Not adopted, with the reason: naming after routing (above); dd-trace-py's prefix concatenation
  by wrapping `Route.handle`/`Mount.handle` (changes the framework classes, and still gives the
  mount-relative answer); logfire's tracer tweak that drops send/receive spans (changes the span
  shape).
* Anti-patterns avoided: Sentry scans the routes once per middleware layer
  (`starlette.py::_http_route_and_source_from_router`), Elastic reads the whole body to capture it,
  `BaseHTTPMiddleware` in the request path (its cost structure is in `starlette/middleware/base.py`:
  a task group, a memory stream and a second task per request; the FastAPI discussions #16332 and
  #16327 measure 1.69x less throughput at 16 connections).
* Contrib 0.67 and later differ from 0.66b3 in four points that affect cost or shape:
  `OTEL_PYTHON_ASGI_EXCLUDE_SPANS`, one `set_attributes` call with the request headers collected
  before span creation, `error.type` on uncaught exceptions, blank entries ignored in the
  exclusion and header lists. Route lookup is unchanged there (still the scan, TODO starlette#804).
  The ported release is 0.66b3, the one that pairs with `opentelemetry-sdk` 1.45.3, the first line
  with the `traceparent` and `tracestate` fixes; moving on is a re-port of those points.

## Measurements

Machine: i7-14700F, Python 3.13.15, kernel 7.0.0; app on cores 20-21, client 22, OTLP sink 23, `flock /tmp/bench.lock`;
allocator explicit (`env -u LD_PRELOAD` = glibc, `LD_PRELOAD=libjemalloc.so.2`); median of 5 reps
(10000 requests per rep in-process, 5 s per rep under uvicorn). `python bench/asgi_bench.py`;
raw results `bench/results/asgi-{glibc,jemalloc}.{md,json}`. Modes: `plain` (no OpenTelemetry), `stock`
(stock SDK + OTLP/HTTP + stock instrumentation), `rust-stock` (rustotel SDK + stock instrumentation),
`rust-ours` (rustotel SDK + this instrumentation). Scenarios: trivial route, path parameter, five child spans
made by the app, 404, the last route of an app with about 630 routes. uvicorn runs use the production command shape
`opentelemetry-instrument uvicorn --fd N app:app` with only the fastapi/starlette instrumentations enabled.

Overhead over plain, CPU us per request (all threads, exporter included), median.

In-process (no sockets), glibc / jemalloc:

| scenario | plain | stock | rust-stock | rust-ours |
|---|---|---|---|---|
| trivial | 32.7 / 32.8 | +276.8 / +261.0 | +84.7 / +79.4 | **+27.3 / +24.2** |
| path param | 45.0 / 45.3 | +286.9 / +269.1 | +90.1 / +84.6 | +28.1 / +25.2 |
| 5 child spans | 58.8 / 58.5 | +481.2 / +468.7 | +87.2 / +80.8 | +29.2 / +25.1 |
| 404 | 20.1 / 20.0 | +272.2 / +267.2 | +76.9 / +71.3 | +25.1 / +20.8 |
| ~630 routes | 267.3 / 264.7 | +530.7 / +482.0 | +356.8 / +292.6 | +52.1 / +25.8 |

Real uvicorn, glibc / jemalloc (CPU per request includes uvicorn and the exporter thread):

| scenario | plain | stock | rust-stock | rust-ours |
|---|---|---|---|---|
| trivial | 68.8 / 67.9 | +299.0 / +287.9 | +119.7 / +119.0 | +58.7 / +55.0 |
| path param | 81.6 / 81.4 | +308.7 / +294.2 | +127.3 / +123.8 | +66.7 / +60.7 |
| 5 child spans | 95.9 / 95.2 | +474.3 / +454.8 | +112.9 / +109.0 | +54.1 / +47.5 |
| 404 | 54.6 / 53.9 | +279.1 / +268.3 | +104.6 / +102.1 | +49.3 / +46.0 |
| ~630 routes | 315.4 / 301.7 | +548.1 / +514.3 | +385.4 / +355.0 | +88.1 / +68.2 |

Requests per second, uvicorn, trivial route, jemalloc: plain 14721, stock 2821, rust-stock 5380, rust-ours 8223;
p50/p99 latency us: 542/576, 2063/16752, 1481/1586, 968/1057 (full tables in `bench/results/`).

**The target (in-process overhead <= ~20 us from ~83) is met on 404 under jemalloc (20.8) and nearly
elsewhere: 24-29 us (jemalloc/glibc), i.e. the 83 us of rust-stock are cut by 65-70 %; it is not met
for every scenario and was not reached for all of them.** Under real uvicorn the exporter thread (3 spans per request
to encode and send) and uvicorn itself make the overhead 46-67 us.

Where the remaining in-process microseconds go (trivial route, glibc, same build):

| piece | us |
|---|---|
| FastAPI instrumentor stack layers (outer `ServerErrorMiddleware`, `ExceptionHandlerMiddleware`) + the middleware coroutine, request excluded | 3.8 |
| server span: `begin` + `finish` (attributes 16, route lookup, context, span start/end) | 6.0 (micro, no route lookup 2.1 more) |
| two `send` messages through `SendProxy` without event spans (status, headers, propagator, content-length, awaitable) | 4.9 |
| two `send` event spans + `receive` | 3.0-3.8 |
| the rest: Python glue of `asgi.py::__call__`, awaitables, GC of the temporaries | ~8 |

Instruction counts (callgrind, `Ir` per request): plain 230.7k, ours without event spans +70k, with +91k before the
last round of changes; the native entry points are 60k of it (begin 35k, send 18k, finish 5k). Per request there are
about 65 `malloc` calls, 37 of them for attribute keys and values copied twice (`attribute_list`, then
`BoundedAttributes::from_items`): the next step is the core API taking borrowed attribute keys
(`SpanBuilder.attributes`), which belongs to the SDK crate, not changed here. `py-spy` (the only profiler
usable here: `perf` is blocked) puts 14 % of the samples in `core.begin` and 16 % in the `send` path.

Route lookup (about 630 routes, one call): stock `_get_route_details` 205 us, ours 1.2 us (`span_details` with name 2.1 us).

## Mutation result

27 mutants, all killed by `tests/asgi_native` + `tests/asgi_conformance` + `tests/asgi_parity` (23 by the first two
within seconds, the rest by the parity battery): the baseline passes, `route-first-partial` survived the first run and
gave `test_the_last_partial_match_names_the_route_when_nothing_matches_fully`. The runner takes the module
cargo reports (the shared `debug/lib_native.so` is stale when a tree is up to date) and copies sources with fresh
modification times for the same reason.

