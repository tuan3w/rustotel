# CONTRACT: what rustotel implements (and what it does not)

Oracle: `opentelemetry-sdk` / `opentelemetry-api` 1.45.3 (`opentelemetry-python` tag `v1.45.3`; 1.44.0 has two advisories, GHSA-xcq7-p3pf-p88h in `tracestate` and GHSA-mf5v-w3w3-f6cg in `traceparent`, fixed in 1.45.1 and 1.45.2).
Each statement below is backed by a row in `porting/*.md` (Python file:line -> Rust item) and,
where testable, by `tests/conformance`, `tests/parity` or the Rust tests. UNVERIFIED items are marked.

## 1. Python package surface (`import rustotel`)

Implemented (stock semantics, same argument names):

* `rustotel.TracerProvider(sampler=None, resource=None, shutdown_on_exit=True, active_span_processor=None, id_generator=None, span_limits=None, *, meter_provider=None, _tracer_configurator=None)`:
  an `opentelemetry.trace.TracerProvider`; `get_tracer(name, version, schema_url, attributes)` with the stock scope identity
  (`InstrumentationScope` equality), caching, empty-name error log, `OTEL_SDK_DISABLED` -> `NoOpTracer`; `add_span_processor`,
  `force_flush(timeout_millis)`, `shutdown()`, `resource`, atexit shutdown, fork handler (ids reseeded, batch workers restarted,
  process-dependent resource refreshed), plus rustotel additions `stats()` (exported / dropped / failed / discarded_at_fork / in_flight / queue_high_water / export_errors / queue_len; `exported + dropped + failed + discarded_at_fork + in_flight + queue_len` equals the spans accepted)
  and `add_otlp_exporter`.
* `Tracer.start_span`, `Tracer.start_as_current_span` (context manager AND decorator, sync and async functions) with
  `name, context, kind, attributes, links, start_time, record_exception, set_status_on_exception, end_on_exit`; context is the API's
  contextvars (`opentelemetry.context`): while `opentelemetry.context._RUNTIME_CONTEXT` is still the stock `ContextVarsRuntimeContext`
  object resolved at first use (checked on every use), the scope reads and writes its `ContextVar` directly (one call each instead of the API wrappers); any replaced
  runtime context goes through `get_current`/`attach`/`detach`. `trace.use_span` exception semantics (record, ERROR status `"Type: message"`, `escaped`, detach order).
  Unsampled traces return `opentelemetry.trace.NonRecordingSpan`.
* `Span` (virtual subclass of `opentelemetry.trace.Span`): `set_attribute(s)`, `add_event`, `add_link`, `update_name`, `set_status`
  (Status or code + description, "ignored" warnings like stock), `record_exception` (stock stacktrace/type formatting), `end`,
  `is_recording`, `get_span_context`, `__enter__/__exit__`; read API of `ReadableSpan`: `name, attributes (a read-only MappingProxyType SNAPSHOT taken at access, arrays as tuples: a mapping obtained earlier does not show later set_attribute calls, stock returns a live view),
  kind, status, events, links, parent, start_time, end_time, resource, instrumentation_scope, instrumentation_info (deprecated), context,
  dropped_attributes/events/links, to_json`.
* Samplers: `ALWAYS_ON/OFF`, `TraceIdRatioBased`, `ParentBased`, `ParentBasedTraceIdRatio`, `OTEL_TRACES_SAMPLER(_ARG)` exactly as the SDK:
  decided in native code when the stock classes are used (also subclasses that do not override `should_sample`/`get_description`);
  any other `Sampler` object is called back from native code (`should_sample(parent_context, trace_id, name, kind, attributes, links)`),
  its `SamplingResult.attributes` / `trace_state` honoured.
* IDs: native random 128/64-bit non-zero ids (stock `RandomIdGenerator` is mapped to native); other `IdGenerator` objects are called back;
  `is_trace_id_random()` drives the `random-trace-id` (0x02) trace flag as in 1.45.
* Limits: `SpanLimits` (stock class, env `OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT`, `OTEL_ATTRIBUTE_COUNT_LIMIT`, `OTEL_SPAN_EVENT_COUNT_LIMIT`,
  `OTEL_SPAN_LINK_COUNT_LIMIT`, `OTEL_EVENT/LINK_ATTRIBUTE_COUNT_LIMIT`, `OTEL_(SPAN_)ATTRIBUTE_VALUE_LENGTH_LIMIT`), oldest-evicted
  attribute semantics (with the SDK's warning on every eviction), dropped counters; attribute values are cleaned like `BoundedAttributes` 1.45: `None`, `bytes`, mappings and nested or mixed sequences are kept, an object of another type becomes `str(value)` (or `None`) with the SDK warning, strings are truncated at any depth with a warning, keys that are not non-empty strings are dropped (warning, counted in `dropped`) or converted with `str()`, same logger names.
* Resource: the stock `opentelemetry.sdk.resources.Resource` (`Resource.create`, `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES`,
  detectors) is used by the Python layer and converted to the native resource; `span.resource` returns that object.
* Export: native `BatchSpanProcessor` on one `std::thread` (never holds the GIL, never blocks the request path: full queue drops the oldest
  and counts, like the stock deque), `OTEL_BSP_SCHEDULE_DELAY/MAX_QUEUE_SIZE/MAX_EXPORT_BATCH_SIZE/EXPORT_TIMEOUT`, `force_flush`, `shutdown`
  with flush; OTLP/HTTP protobuf (`application/x-protobuf`, `/v1/traces`) byte-identical to the stock encoder output, `OTEL_EXPORTER_OTLP_(TRACES_)ENDPOINT/HEADERS/TIMEOUT/COMPRESSION`
  (`none`, `gzip`, `deflate`), retry with exponential backoff + jitter on 429/502/503/504, `Retry-After` (seconds or HTTP-date) and connection errors including timeouts (the 1.45 rule), `max_request_size` (64 MiB before compression), keep-alive connection.
* Hook-up: entry points `opentelemetry_configurator: rustotel` (select with `OTEL_PYTHON_CONFIGURATOR=rustotel`; reuses the stock
  `_initialize_components`, swaps `_init_tracing`) and `opentelemetry_tracer_provider: rustotel` (`OTEL_PYTHON_TRACER_PROVIDER=rustotel`, never raises:
  invalid config => `NoOpTracerProvider`); `rustotel.install()`.
* Degrade: `import rustotel` raises `ImportError` with an explicit message when `_native` cannot be imported.

## Protocol selection (changed: unset now means gRPC)

| `OTEL_EXPORTER_OTLP_(TRACES_)PROTOCOL` | with `OTEL_TRACES_EXPORTER=otlp` |
|---|---|
| unset | native OTLP/gRPC, plaintext (SDK default; earlier rustotel versions used HTTP) |
| `grpc` | native OTLP/gRPC, plaintext; TLS needs fall back to the stock exporter with a warning |
| `http/protobuf` | native OTLP/HTTP |
| other | stock SDK exporter, warning |

`rustotel.install()` and the `opentelemetry_tracer_provider` entry point use the same rule. Passing
`protocol=` to `rustotel.OTLPSpanExporter` overrides it; without it the class reads the environment and
defaults to `http/protobuf` when the variable is unset.

## 2. NOT implemented / deviations

| item | what happens |
|---|---|
| gRPC with TLS (`https://` endpoint, a scheme-less `host:port`, `OTEL_EXPORTER_OTLP_INSECURE=false`) or a non-`host:port` gRPC target (`unix:`, `dns:///`) | the configurator logs a WARNING naming the reason and runs the STOCK `_init_tracing`; `rustotel.install()` raises `RuntimeError`. Plaintext gRPC (`OTEL_EXPORTER_OTLP_PROTOCOL=grpc`, the distro default, `http://host:4317`) is served natively. |
| HTTPS, certificates, client certs, proxies, redirects | `https://` endpoints are a configuration error; `*_CERTIFICATE`/`*_CLIENT_*` are ignored with a warning |
| other trace exporters (`console`, ...), custom `span_processors` / `export_span_processor` / `tracer_configurator` passed to the SDK configurator, `OTEL_PYTHON_TRACER_CONFIGURATOR` | WARNING and the stock `_init_tracing` is used for the whole tracing setup |
| Python `SpanProcessor`s added with `provider.add_span_processor` | supported: `on_start(span, parent_context)` / `_on_ending` / `on_end(span)` are called with the native span (read API incl. `to_json`). They are the slow path (a Python call per span), they run AFTER the native processors, and `_on_ending` runs before the native end (stock: after). Not instances of `ReadableSpan`; reference cycles through providers, processors, tracers and spans are collected (`__traverse__`), except cycles through a Python sampler or id generator that refers back to its provider. |
| the stock `OTLPSpanExporter` / stock `BatchSpanProcessor` objects on a rustotel provider | work as ordinary Python processors/exporters over the native span (slow path). The native exporter (`rustotel.OTLPSpanExporter`) works only inside a native processor (it has no `export()`); `rustotel.BatchSpanProcessor` / `rustotel.SimpleSpanProcessor` are factory functions (no `isinstance`, no subclassing). A native `SimpleSpanProcessor` blocks the calling thread while exporting but never the interpreter (the GIL is released). |
| `isinstance(span, opentelemetry.sdk.trace.ReadableSpan/Span)`, `isinstance(provider, opentelemetry.sdk.trace.TracerProvider)` | false (native `Span` is registered as a virtual subclass of `opentelemetry.trace.Span` only; `rustotel.TracerProvider` is an `opentelemetry.trace.TracerProvider`, so SDK internals such as `_active_span_processor` do not exist) |
| logging at interpreter exit | `_mark_shutdown` waits up to 2 s for native threads that are inside a logging call; afterwards native diagnostics go to stderr |
| `rustotel.install()` with another provider already global | raises `RuntimeError` (a second call after a successful install returns the installed provider) |
| SDK-internal metrics (`OTEL_PYTHON_SDK_INTERNAL_METRICS_ENABLED`, `meter_provider=`) | accepted and ignored; application metrics stay on the stock SDK |
| `ConcurrentMultiSpanProcessor` as a native construct | pass it as `active_span_processor`: it is called like any Python processor |
| composite samplers (`_sampling_experimental`), third-party resource detector entry points, `ConsoleSpanExporter` (stock class re-exported) | not ported |
| attribute cleaning edge cases | a `maxlen` of 0 still logs the warnings about keys that are not strings (the stock container drops everything first); `str(value)` of an object outside the attribute types is evaluated while the call converts its arguments; nesting deeper than 200 levels raises `RecursionError`; an `IntEnum`/`str` subclass is stored as its plain `int`/`str` value; `host.id` on Windows is not detected (no registry access without `unsafe`) |
| ints outside int64 | kept in `span.attributes` (as stock); the encoder drops that attribute and logs `Failed to encode key ...` at export time like stock (timing of the log differs: parity xfail) |
| lone surrogates in `str` | become U+FFFD (a Rust `String` cannot hold them; stock drops the attribute at export) |
| `TracerProvider(resource=Mock())` | `TypeError` (the resource is converted at construction); non-`str` `trace_state` of a `SpanContext` is parsed as a header |
| Rust-core resource detectors (`rustotel_core::resource`, used by Rust embedders only: the Python package builds its `Resource` with the stock `Resource.create`) | `os`/`host` read `/proc` and `/etc` on Linux and `/usr/bin/uname` (`-s -r -v -n`) on other Unix, where stock calls `platform` and `socket`; `process.owner` only on Linux (stock: only when `psutil` is installed); on Windows `os` reports `os.type` only and `host.name` falls back to `COMPUTERNAME` |
| free-threaded CPython | out of scope (`gil_used = true`) |
| real `fork()` of Rust-only embedders | `rustotel_core::{ids,batch}::after_fork_child()` must be called by the embedder (the Python package does it via `os.register_at_fork`) |
| `panic` | release profile uses `panic = "unwind"` so a panicking exporter is contained by the batch worker (`export_errors` counter) and PyO3 turns a panic into `PanicException` |
| dropping a provider/processor | never blocks: the worker flushes within the default 30 s in the background; an export in flight at drop time is cancelled, so spans still queued then may be lost. `shutdown()` is the blocking path (GIL released) |
| fork | the child rebuilds its exporter from the exporter factory when the parent was mid-export; queued spans of the parent are discarded in the child (`discarded_at_fork`) |

## 3. Rust API (crates)

`rustotel-core` (no dependencies): `TracerProvider::builder()`, `Tracer::start_span(SpanBuilder)`, `Span` (`&mut self` mutators, `end()` freezes
into `Arc<SpanData>`), `SpanProcessor` / `SimpleSpanProcessor` / `BatchSpanProcessor` (+`BatchConfig::from_env`, `BatchStats`), `SpanExporter`,
`InMemorySpanExporter`, `Sampler` + `always_on/off`, `TraceIdRatioBased`, `ParentBased`, `IdGenerator` + `RandomIdGenerator`, `SpanLimits`,
`Resource`, `InstrumentationScope`, `TraceState`, W3C `extract_trace_context`/`inject_trace_context`, `diag` handler hook.
`rustotel-otlp`: `encode::encode_export_request`, `OtlpConfig::from_env`, `OtlpHttpExporter`. Differences from the Python API (explicit parent
context instead of ambient context, `Result` where Python raises) are in `porting/core-a.md`.
