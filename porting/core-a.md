# rustotel-core (A): attributes, limits, ids, sampling, span, tracer, provider, scope, types

Upstream: opentelemetry-python v1.45.3 (`0d6a1375`). Crate: `crates/rustotel-core` (zero dependencies, `#![forbid(unsafe_code)]`).
Paths are relative to `opentelemetry-sdk/src/opentelemetry/sdk/` (`sdk`) or
`opentelemetry-api/src/opentelemetry/` (`api`).

## Source mapping

| Python file:lines | Rust item | status | intentional deviation + why |
|---|---|---|---|
| `api/attributes/__init__.py:23-98` `_clean_attribute_value`, `_is_non_custom_str` | `attributes::clean_value` (+ `convert/value.rs` in `rustotel-py` for what only Python can see) | ported | One recursive cleaner for every attribute value (1.45 dropped `_clean_attribute` and the extended variants): `None`, `bool`, `int`, `float` and `bytes` are kept (bytes are never decoded or truncated), `str` is truncated to `max_value_len` characters with `String attribute value exceeds max length of %d, truncating.` on every truncation, a sequence becomes an array and a mapping a map with its values cleaned and its empty keys dropped (`invalid attribute key `%s`. must be non-empty string. Dropping key from attributes.`), at any depth and with any element types. Any other object is a `Value::Unsupported(Opaque { type_repr, text })`: the warning `Invalid type `%s` for attribute value. ...` (logger `opentelemetry.attributes`, `%s` = `str(type(value))`) and `str(value)` (`text`, filled by the binding when the type defines `__str__`/`__repr__`) or `None`; the result of `str()` is not truncated. The binding also converts mapping keys: a `str` stays, another falsy key is dropped (`invalid attribute key ...`), a truthy non-`str` key warns (`Invalid type `%s` for attribute key `%s`, must be a str. ...`) and becomes `str(key)` when its type defines `__str__`/`__repr__`, else the pair is dropped; keys that collide after `str()` keep the first position and the last value. At the top level a dropped key is passed on as `Value::Rejected` so that it counts in `dropped`. Nesting deeper than 200 levels raises `RecursionError` (stock: the interpreter recursion limit). An `int` outside `i64` is `Value::BigInt(decimal string)`: kept like stock, only the OTLP encoder rejects it. Checked against the stock `BoundedAttributes` on the cases of `tests/conformance/rustotel_specific/test_attribute_cleaning.py`. |
| `api/attributes/__init__.py` `_clean_extended_attribute*` | not needed | n.a. | Removed upstream in 1.45.0: the extended cleaning is now the only cleaning (see the row above). |
| `api/attributes/__init__.py:101-243` `BoundedAttributes` | `attributes::BoundedAttributes` (`new`, `from_items`, `frozen`, `set`, `set_items`, `freeze`, ...) | ported | `__setitem__` (`set`) and `_set_items` (`from_items`, `set_items`): `maxlen == 0` counts a drop before any validation and logs nothing; an empty key (any key that is not a non-empty `str` reaches the core as `Value::Rejected`) warns (`invalid key `%s`. must be non-empty string. Dropping key from attributes.` for `__setitem__`, `invalid attribute key ...` for `_set_items`) and counts in `dropped`; a full map evicts the oldest entry with the warning `Attributes dict is full. Dropping the oldest key-value pair from attributes to make space for the new key-value pair.` on every eviction; setting an existing key deletes it and re-inserts it at the end without eviction. `Immutable` displays `Cannot mutate immutable BoundedAttributes`. **Deviations:** `_set_items` cleans every item before inserting any, here each item is cleaned and inserted in turn (the same entries, `dropped` and warnings, only the order of the warnings differs); `max_value_len < 0` is not representable (`usize`; the Python limits are range checked by the provider); `maxlen == 0` still logs the key warnings the binding emits while converting; `__deepcopy__` is `Clone`. |
| `sdk/util/__init__.py:31-88` `BoundedList` | `attributes::BoundedVec` | ported | `deque(maxlen)` semantics incl. `maxlen == 0`; `extend` = sequential `push` (same `dropped` total as Python's `to_drop` arithmetic). `__getitem__` is `get`; negative indices are not supported. `BoundedDict` (deprecated, unused) not ported. |
| `sdk/util/__init__.py` `ns_to_iso_str`, `get_dict_as_key` | not ported | not-ported | Only used by `ReadableSpan.to_json` / the metrics SDK. |
| `sdk/trace/id_generator.py:10-72` `IdGenerator`, `RandomIdGenerator` | `ids::IdGenerator`, `ids::RandomIdGenerator`, `ids::after_fork_child` | ported | Python draws `random.getrandbits(64/128)` (Mersenne Twister, process-global, reseeded by `os.fork`); Rust uses a per-thread xoshiro256++ (reference vector checked) seeded with 256 bits from `entropy::random_bytes` (`/dev/urandom`; fallback: std `RandomState` keys + clock + pid + counter). The generation counter bumped by `after_fork_child()` makes every thread-local generator reseed on its next draw. Never returns 0 (loop, like the `while == INVALID` of Python). `is_trace_id_random` default `false`, `RandomIdGenerator` `true`. Not a CSPRNG (neither is Python's). |
| `sdk/trace/sampling.py:147-159` `Decision` | `sampling::Decision` | ported | |
| `sdk/trace/sampling.py:162-187` `SamplingResult` | `sampling::SamplingResult` | partial | `attributes: Option<Vec<..>>`: `None` = "the span keeps the attributes passed to `start_span`" (what the built-ins return for a recorded span, saving a copy); a DROP decision returns `Some(vec![])` (Python: empty mapping). `MappingProxyType` immutability is Rust ownership. `trace_state: Option<Arc<TraceState>>` (`None` => empty). |
| `sdk/trace/sampling.py:190-206` `Sampler` | `sampling::Sampler` (`should_sample(&SamplingParams)`, `description`) | ported | The sampler receives the *parent span context* (`SamplingParams.parent`) instead of a `Context` (decision: the Rust core has no ambient context); `get_current_span(parent_context).get_span_context()` is done by the caller. The unused `trace_state` parameter of `should_sample` is dropped. Custom Python samplers are wrapped by the bindings. |
| `sdk/trace/sampling.py:209-243` `StaticSampler`, `ALWAYS_ON/OFF` | `sampling::StaticSampler`, `always_on()`, `always_off()` | ported | Descriptions `AlwaysOnSampler`/`AlwaysOffSampler`. Constants become constructor functions (each call allocates an `Arc`). |
| `sdk/trace/sampling.py:246-298` `TraceIdRatioBased` | `sampling::TraceIdRatioBased` | ported | `bound = round(rate * 2**64)`: the product is exact (power-of-two scaling) and `f64::round_ties_even` is Python's banker's `round()`; `bound` is `u128` (can be `2**64`). `rate` outside `[0,1]` -> `Err("Probability must be in range [0.0, 1.0].")`; NaN passes the range check in Python and `round(nan)` raises `ValueError("cannot convert float NaN to integer")` (same `Err` here). Decision uses the 64 low bits: `(trace_id & (2**64-1)) < bound`. Description uses Python's `repr(float)` (`value::py_float_repr`: `0.5`, `1.0`, `1e-05`). |
| `sdk/trace/sampling.py:301-432` `ParentBased` | `sampling::ParentBased` | ported | Fields are public; `ParentBased::new(root)` has the SDK defaults. A parent that is `None` or invalid selects the root sampler. `ParentBasedTraceIdRatio` = `parent_based_traceidratio(rate)`, `DEFAULT_ON/OFF` = `default_on()/default_off()`. |
| `sdk/trace/sampling.py:128-141` `AlwaysRecordSampler` | `sampling::AlwaysRecordSampler` | ported | New in 1.45.0: `DROP` becomes `RECORD_ONLY`, attributes and trace state of the root result are kept, description `AlwaysRecordSampler{<root>}`. The bindings map the stock class (and subclasses that keep `should_sample`/`get_description`) to it. |
| `sdk/trace/sampling.py:435-488` `_get_from_env_or_default`, `_get_parent_trace_state` | `sampling::from_env_or_default[_with]` | ported | `OTEL_TRACES_SAMPLER` lowercased, unknown => `Couldn't recognize sampler %s.` + default; ratio samplers parse `OTEL_TRACES_SAMPLER_ARG` with Python `float()` syntax (whitespace, `_`, `inf`/`nan`) and build the sampler inside the same `try` as 1.45: a missing, unparsable or out-of-range (including `nan`) argument => `Could not convert TRACES_SAMPLER_ARG to float. Using default rate 1.0.` and rate `1.0`, no error (1.44 raised the `ValueError` of an out-of-range rate), so the function returns the sampler. `_with(env)` takes an `EnvLookup` (tests, no process-global state); `from_env_or_default()` is `_with(&process_env)`. The `_KNOWN_SAMPLERS` entry-point extension (`opentelemetry_traces_sampler`) is the bindings' configurator. |
| `sdk/trace/_sampling_experimental/` (composite samplers) | not ported | not-ported | Private, experimental, unused by the production configuration. |
| `sdk/trace/__init__.py:323-374` `EventBase`, `Event` | `types::Event` | ported | `attributes` is an immutable `BoundedAttributes` (its `dropped()` is `dropped_attributes`); `timestamp` defaults to `time_ns()` at `add_event`. |
| `sdk/trace/__init__.py:377-389` `_check_span_ended` | `Span::reject_if_ended` | ported | `Tried calling %s on an ended span.` with the Python function names (`_add_event`, `_add_link`, `update_name`, `set_status`). Logger `opentelemetry.sdk.trace`. |
| `sdk/trace/__init__.py:392-393` `_is_valid_link` | `span::is_valid_link` | ported | `context.is_valid or attributes or trace_state`. "attributes" is the ORIGINAL argument: `BoundedAttributes::attempted()` counts every pair offered (valid or not), so links built by the host with `BoundedAttributes::from_items` behave exactly like Python, including an invalid-context link whose attributes are all rejected (kept). |
| `sdk/trace/__init__.py:396-453` `ReadableSpan` | `span::SpanData` (+ `dropped_attributes/events/links`) | partial | A plain struct filled by the tracer. Python's lazily-defaulted `Resource.create({})` and `instrumentation_info` (deprecated since 1.11.1) are not modelled; `scope` is always present. `to_json` / `_format_*` (lines 524-602) not ported: only the Python bindings' `ReadableSpan` facade needs it. |
| `sdk/trace/__init__.py:590-729` `SpanLimits` | `limits::SpanLimits`, `LimitArgs`, `Limit` | ported | Same precedence and the same quirk (`UNSET` global => `max_attributes` falls back to 128, so `_UnsetLimits.max_attributes == 128`). Env var empty after `strip()` => no limit; `int()` syntax (sign, `_`) with saturation to `i64` for absurd values; `ValueError` text identical (`{ENV} must be a non-negative integer but got {value}`, where `value` is the stripped lowercase env string, or the integer when it is negative), carried by `ConfigError`. The keyword arguments of `SpanLimits(...)` are `LimitArgs` (each `Option<Limit>`: `None` = read env, `Limit::Unset` = `SpanLimits.UNSET` = -1, `Limit::Value(i64)`; `Limit::from_int` maps -1), resolved by `SpanLimits::resolve(args, env)`; `SpanLimits::from_env()` is `SpanLimits()`. `SPAN_ATTRIBUTE_COUNT_LIMIT` (module constant kept for backward compat) not ported. |
| `sdk/trace/__init__.py:741-860` `Span.__init__`, `_new_links` | `span::Span::new` (crate-private), `span::new_links` | ported | Span attributes bounded by `max_span_attributes`/`max_span_attribute_length`; event attributes by `max_event_attributes`/`max_attribute_length`; link attributes by `max_link_attributes`/`max_attribute_length`; links beyond `max_links` drop the oldest. `Span` cannot be built outside a tracer (`__new__` check). Mutation goes through `&mut self` on an `Arc<SpanData>` that is uniquely owned until `end()` (`Arc::get_mut`), so `end()` hands the same allocation to the processors with no copy and the whole thing needs no lock and no `unsafe`. |
| `sdk/trace/__init__.py:860-922` `set_attributes`, `set_attribute`, `add_event`, `add_link` | `Span::set_attributes`, `set_attribute`, `add_event`, `add_link` | ported | `Setting attribute on ended span.` for the attribute setters. `add_event` cleans/bounds the attributes *before* the ended check (so cleaning warnings still appear on an ended span, like Python). |
| `sdk/trace/__init__.py:943-954` `Span.start` | tracer `start_span` | partial | `start()` on a started span and `end()` on a not-started span (`RuntimeError`) are unreachable: the tracer builds started spans. `on_start` is called by the tracer right after construction (`Span::run_on_start`). |
| `sdk/trace/__init__.py:956-978` `Span.end` | `Span::finish` + `EndedSpan::dispatch` (`Span::end` calls both) | ported | `finish` sets `end_time` (`None` => now), freezes the attributes and calls `on_ending` on every processor; it returns an `EndedSpan` (or warns and returns `None` when already ended). `EndedSpan::dispatch` then calls `on_end` on every processor with the frozen `Arc<SpanData>` (Python's multi-processor loops twice, so the order is all `_on_ending` then all `on_end`). The split lets a host release its span borrow and its GIL before `on_end`, which may block (`SimpleSpanProcessor` exports synchronously). Processors are read from the provider's live list at `finish` (a processor added after the span started still sees `on_end`). `record_end_metrics` (internal SDK metrics, `OTEL_PYTHON_SDK_INTERNAL_METRICS_ENABLED`, default off) not ported: needs the metrics SDK. |
| `sdk/trace/__init__.py:980-1000` `set_status` | `Span::set_status`, `set_status_code`, `set_status_ignoring_description` | ported | Python's polymorphic `set_status(Status | StatusCode, description)` is three methods; ignored when OK is already set or the new code is UNSET; `Description %s ignored. Use either `Status` or `(StatusCode, Description)`` warning for the `Status + description` form. |
| `sdk/trace/__init__.py:1002-1024` `Span.__exit__` | `Span::handle_exception(&ExceptionInfo, escaped)` (the single implementation, `Span::handles_exceptions` tells a host whether it is worth building the `ExceptionInfo`), `Span::exit(Option<&ExceptionInfo>)` | ported | Records the exception if `record_exception`, sets ERROR `ExceptionInfo::error_description()` (`"{type}: {message}"`) if `set_status_on_exception`, only while recording. `exit` is `handle_exception(.., escaped = true)` then `end()`; the python `use_span` uses `escaped = false`. |
| `sdk/trace/__init__.py:1026-1046` `record_exception` | `Span::record_exception(&ExceptionInfo, attrs, timestamp, escaped)` | ported | The host fills `ExceptionInfo` (type FQN, message, formatted traceback; the bindings call `traceback.format_exception`). Attribute order `exception.type, message, stacktrace, escaped` then `dict.update` semantics for caller attributes (existing keys keep their position). |
| `sdk/trace/__init__.py:1057-1063` `_TracerConfig` | `configurator::TracerConfig` | ported | |
| `sdk/util/_configurator.py`, `sdk/util/instrumentation.py:170-179` `RuleBasedConfigurator`, `_scope_name_matches_glob` | `configurator::RuleBasedConfigurator` (not generic: tracers are its only user), `scope_name_matches_glob` (the private `fnmatch`) | ported | `fnmatch.fnmatch` on POSIX (`*`, `?`, `[seq]`, `[!seq]`, unmatched `[` literal). A configurator is a `Fn(&InstrumentationScope) -> Result<TracerConfig, String>`; `Err` stands for a raised exception => `Failed to create a Tracer Config for ..., using default Tracer config` (error log) and the default config. |
| `sdk/trace/__init__.py:1066-1094` `Tracer` | `tracer::Tracer` | ported | `Clone`; `is_enabled()` reads an `Arc<AtomicBool>` shared with the provider's registry (so `_set_tracer_configurator` updates existing tracers). `Tracer.resource` = `Tracer::resource()` (the provider's current resource). `start_as_current_span` is the bindings' job (needs the contextvars API). |
| `sdk/trace/__init__.py:1138-1220` `Tracer.start_span` | `Tracer::start_span(SpanBuilder) -> StartedSpan` | ported | Same flow and order of generator calls (trace id *before* the sampler for a root, span id after it). Parent given explicitly (`SpanBuilder.parent`), invalid/`None` => root. Disabled tracer => `NonRecording(parent context)`; tracer of a disabled provider => `NonRecording(INVALID_SPAN_CONTEXT)` (`NoOpTracer`). Flags: SAMPLED if the decision samples, `\| RANDOM_TRACE_ID` (root: `id_generator.is_trace_id_random()`, child: the parent's flag); trace state = the sampling result's (else the shared empty state); a non-recording decision returns `NonRecording(context with the new ids)`. Allocation per recorded span: one `Arc<SpanData>`, the name, the scope/resource `Arc` clones; no allocation for the trace state of a root span. `record_end_metrics` not ported (see `Span.end`). |
| `sdk/trace/__init__.py:1253-1296` `TracerProvider.__init__` | `provider::TracerProviderBuilder::build() -> Result<TracerProvider, ConfigError>` | ported | Order as in Python (id generator, resource, sampler from env, limits from env); `Err` carries the `ValueError` text (a bad span limit). `OTEL_SDK_DISABLED` (`strip().lower() == "true"`) or `.disabled(bool)`. `shutdown_on_exit`/atexit: the bindings call `shutdown` (decision recorded in the skeleton). `ConcurrentMultiSpanProcessor` (thread pool + `register_at_fork` re-init) not ported: processors are always called sequentially (`SynchronousMultiSpanProcessor`), which is what `TracerProvider()` uses by default. `meter_provider` (internal metrics) not ported. |
| `sdk/trace/__init__.py:1298-1300` `_handle_fork` | `TracerProvider::after_fork_child` | partial | Merges `Resource::process_dependent()`. Python also re-creates `_tracers_lock`; a Rust `Mutex` cannot be replaced, so a fork that lands while another thread holds the (nanosecond-long) registry/resource lock would leave it locked in the child. Same hazard class as Python's other locks; accepted, documented. Call `ids::after_fork_child()` once per process too. |
| `sdk/trace/__init__.py:1302-1317` `_set_tracer_configurator` | `TracerProvider::set_tracer_configurator` | ported | |
| `sdk/trace/__init__.py:1319-1325` `_update_resource` | `TracerProvider::update_resource` | ported | `resource = resource.merge(new)` under a write lock; new spans and tracers see it, spans already started keep the old `Arc`. |
| `sdk/trace/__init__.py:1335-1391` `TracerProvider.get_tracer` | `TracerProvider::tracer(InstrumentationScope) -> Tracer` | ported | Cached by `InstrumentationScope.__eq__` (name, version, schema_url, attributes as a mapping; `None` == `""` schema url) in a `Vec` (linear scan; a handful of scopes). Empty name logs `get_tracer called with missing module name.` (error) and keeps `""`. Disabled provider: no caching, `NoOpTracer` semantics (`TracerProvider::is_disabled()` lets the bindings return the API's own `NoOpTracer`). `InstrumentationInfo` (deprecated) not ported. The registry stores `(scope, enabled-flag)` only, never a `Tracer`, so a dropped provider is freed (no `Arc` cycle). |
| `sdk/trace/__init__.py:1390-1425` `add_span_processor`, `shutdown`, `force_flush` | `TracerProvider::add_span_processor`, `shutdown`, `force_flush(Duration)` | ported | Copy-on-write list (`+=` on a tuple). `force_flush`: sequential, one deadline, each processor gets the remaining time truncated to whole milliseconds, a processor reached after the deadline is skipped and the result is `false`, a `false` answer does not stop the loop. Monotonic `Instant` instead of `time_ns()`. |
| `sdk/util/instrumentation.py:73-163` `InstrumentationScope` | `scope::InstrumentationScope` | ported | `__eq__` = (name, version, `schema_url or ""`, attributes as a mapping: order-insensitive, `1 == True`); the Python `__hash__` (name, version, schema_url) is not needed (linear registry). Attributes are cleaned through `BoundedAttributes` by `InstrumentationScope::with_attributes`. `__repr__` = `Display`. `to_json`/`__lt__` not ported. |
| `api/trace/status.py:10-68` `Status`, `StatusCode` | `types::Status`, `StatusCode` | ported | A falsy description (`""`) is stored without a warning; a non-`str` description (`Invalid status description type`) cannot be expressed. |
| `api/trace/span.py:196-224, 439-520, 597-616` `SpanContext`, `TraceFlags`, `format_*_id` | `types::SpanContext`, `TraceFlags`, `format_trace_id/span_id` | ported | Ids are `u128`/`u64`: Python ints outside the range (negative or too large) are "invalid" in Python; the bindings must map them to 0. `SpanContext.__eq__` is tuple equality; the Rust derive compares `TraceState` structurally (RotelCoreB owns it). |
| `api/trace/__init__.py:121-145` `Link` | `types::Link` | ported | `attributes` is a `BoundedAttributes` built by the host (`from_items`), which remembers how many pairs it was offered (see `_is_valid_link`). |

## unsafe

None. `rustotel-core` contains no `unsafe` block (the thread-local RNG is `Cell`, the span mutation is `Arc::get_mut`).

## Verification

`cargo test --locked -p rustotel-core` (lib unit tests + `tests/test_trace.rs`, `tests/test_sampling.rs`, `tests/provider_env.rs`); `tests/hot_path.rs` is an `#[ignore]`d micro-benchmark
(`cargo test --release -p rustotel-core --test hot_path -- --ignored --nocapture`): ~160 ns for start+end of an attribute-less server span on the dev box (no `BatchSpanProcessor`).

## Tests

Rust ports live in `crates/rustotel-core/tests/` (`test_trace.rs`, `test_sampling.rs`, `provider_env.rs`, shared helpers in `common/{values,harness}.rs`) and in `#[cfg(test)]` modules (`attributes.rs`, `ids.rs`, `types.rs`).
Tests of the Python-only API surface (context API, `use_span`, `start_as_current_span`, deprecation warnings, `Mock` objects, `os.fork`) are classified n.a. here
and covered (or classified) by the pytest conformance suite. The Rust test name is the `snake_case` of the upstream name; every ported test carries a `// ported from ...` comment.

### `opentelemetry-sdk/tests/trace/test_trace.py`

| test | status | Rust test / reason |
|---|---|---|
| TestTracer::test_no_deprecated_warning | n.a. | Python `DeprecationWarning` of `InstrumentationInfo`, not ported |
| TestTracer::test_extends_api | n.a. | Python class hierarchy (covered by RotelPy/RotelConf `isinstance(tracer, trace_api.Tracer)`) |
| TestTracer::test_shutdown | ported (partial) | `test_shutdown` (each processor shut down once, in order); the `atexit` / `shutdown_on_exit` subprocess parts are n.a. (bindings own the atexit hook) |
| TestTracer::test_tracer_provider_accepts_concurrent_multi_span_processor | n.a. | `ConcurrentMultiSpanProcessor` not ported (see table) |
| TestTracer::test_tracer_provider_updates_process_dependent_resource_after_fork | ported (in spirit) | `provider_env.rs::after_fork_child_merges_the_process_dependent_resource` (the `process` detector is enabled through the environment and the stale `process.pid` must become the real one; no `os.fork` in Rust, the real fork flow is the ported pytest `tests/conformance/sdk/trace/test_trace.py`) |
| TestTracer::test_get_tracer_sdk | ported | `test_get_tracer_sdk` |
| TestTracer::test_get_tracer_sdk_returns_same_tracer_when_called_with_same_instrumentation_scope | ported | same name (+ order-insensitive attribute equality, `None` vs `""` schema url) |
| TestTracer::test_get_tracer_sdk_sets_default_tracer_config_if_configurator_raises | ported | same name |
| TestTracer::test_get_tracer_with_sdk_disabled | ported | same name (`is_disabled()`, NoOp start) |
| TestTracer::test_start_span_returns_invalid_span_if_not_enabled | ported | same name |
| TestTracerSampling::test_default_sampler | ported | same name |
| TestTracerSampling::test_default_sampler_type | ported | same name (description comparison instead of `isinstance`) |
| TestTracerSampling::test_sampler_no_sampling | ported | same name (the "env factory not called" assertion is n.a.: an explicit sampler never reads the env) |
| TestTracerSampling::test_sampler_with_env | ported | same name (injectable env) |
| TestTracerSampling::test_ratio_sampler_with_env | ported | same name |
| TestTracerSampling::test_ratio_sampler_with_out_of_range_env_arg_does_not_raise / _with_negative_env_arg_does_not_raise / _with_env_arg_lower_boundary / _with_env_arg_upper_boundary | ported | same names (new in 1.45: the out-of-range rate becomes the default `1.0` instead of an error) |
| TestSpanCreation::test_start_span_invalid_spancontext | ported | same name |
| TestSpanCreation::test_instrumentation_info | ported (partial) | same name on `SpanData.scope`; `InstrumentationInfo` + `DeprecationWarning` n.a. |
| TestSpanCreation::test_invalid_instrumentation_info | ported (partial) | same name (error log, `""` name/version/schema); `get_tracer(None)` and `InstrumentationInfo` n.a. |
| TestSpanCreation::test_span_processor_for_source | ported (in spirit) | same name: all tracers/spans of a provider share its processor list (no `_span_processor` attribute) |
| TestSpanCreation::test_start_span_implicit | ported (partial) | same name; the `get_current_span`/`use_span` parts are Python-context level |
| TestSpanCreation::test_start_span_explicit | ported (partial) | same name; same |
| TestSpanCreation::test_start_span_preserves_parent_random_trace_id_flag | ported | same name (+ `root_span_random_trace_id_flag_follows_generator`) |
| TestSpanCreation::test_start_as_current_span_implicit / _explicit / _decorator / _no_end_on_exit | n.a. | context API (`start_as_current_span`) lives in the bindings; covered in the pytest suite |
| TestSpanCreation::test_explicit_span_resource | ported | same name (`Arc::ptr_eq` instead of `is`) |
| TestSpanCreation::test_update_resource | ported | same name |
| TestSpanCreation::test_default_span_resource | ported | same name (`unknown_service:python3`: the process executable is pinned with `set_process_info`) |
| TestSpanCreation::test_span_context_remote_flag | ported | same name |
| TestSpanCreation::test_disallow_direct_span_creation | n.a. | `Span::new` is crate-private in Rust |
| TestSpanCreation::test_surplus_span_links | ported | same name (+ dropped count) |
| TestSpanCreation::test_surplus_span_attributes | ported | same name (+ dropped count) |
| TestReadableSpan::test_links / test_events | n.a. | direct `ReadableSpan(...)` construction with arbitrary sequences; the data model is exercised through spans |
| TestReadableSpan::test_event_dropped_attributes | ported | same name |
| TestReadableSpan::test_link_dropped_attributes | ported | same name |
| TestReadableSpan::test_deepcopy | ported | same name (`Clone`) |
| TestSpan::test_basic_span | n.a. | `_Span("name", Mock(...))` direct construction |
| TestSpan::test_attributes | ported | same name |
| TestSpan::test_invalid_attribute_values | ported | same name (1.45 form: an object without `__str__`/`__repr__` is stored as `None`) |
| TestSpan::test_byte_type_attribute_value | ported | same name (bytes are kept as bytes) |
| TestSpan::test_sampling_attributes | ported | same name (+ sampler replacing attributes, RECORD_ONLY flags) |
| TestSpan::test_events | ported | same name |
| TestSpan::test_events_are_immutable | n.a. | Python `setattr` on an `Event` (Rust: no setters; attributes immutability is in `test_event_attributes_are_immutable`) |
| TestSpan::test_event_attributes_are_immutable | ported | same name |
| TestSpan::test_setting_event_attributes | ported | same name (renamed in 1.45 from `test_invalid_event_attributes`: nothing is rejected any more) |
| TestSpan::test_links / test_add_link | ported | same names |
| TestSpan::test_add_link_with_invalid_span_context | ported (partial) | same name; `add_link(None)` n.a. |
| TestSpan::test_add_link_with_invalid_span_context_with_attributes | ported | same name |
| TestSpan::test_add_link_with_invalid_span_context_with_tracestate | ported | same name (`TraceState::from_header`; the Python test passes a `str` trace state) |
| TestSpan::test_update_name | ported | same name |
| TestSpan::test_start_span | ported (partial) | same name (status part); double start / end-before-start unreachable |
| TestSpan::test_start_accepts_context | ported | same name (`on_start` receives the parent context) |
| TestSpan::test_span_override_start_and_end_time | ported | same name |
| TestSpan::test_span_set_status | ported | same name |
| TestSpan::test_ended_span | ported | same name (every ended-span warning text) |
| TestSpan::test_error_status / test_status_cannot_override_ok / test_status_cannot_set_unset / test_last_status_wins | ported | same names via `Span::exit` (the `use_span` variant is Python-level) |
| TestSpan::test_record_exception_fqn / test_record_exception / _with_attributes / _escaped / _with_timestamp / _with_attributes_and_timestamp / _out_of_scope | ported | same names with `ExceptionInfo` (traceback formatting is the bindings'; stack-trace text assertions use a synthetic trace) |
| TestSpan::test_record_exception_context_manager | ported (partial) | same name through `Span::exit` (`record_exception` flag) |
| TestSpanProcessor::test_span_processor | ported | same name (start/ending/end order, 1 and 2 processors) |
| TestSpanProcessor::test_add_span_processor_after_span_creation | ported | same name |
| TestSpanProcessor::test_to_json / test_attributes_to_json | n.a. | `ReadableSpan.to_json` not ported (bindings facade) |
| TestSpanLimits::test_limits_defaults / _attribute_length_limits_code / _values_code / _values_env | ported | same names (injectable env) |
| TestSpanLimits::test_span_limits_env / _global_env / _default_to_env / _code / test_span_no_limits_env / _code / test_span_zero_global_limit / _nonzero_model / _unset_model | ported | same names |
| TestSpanLimits::test_dropped_attributes | ported | same name |
| TestSpanLimits::test_invalid_env_vars_raise | ported | same name |
| TestTraceFlags (9 tests) | ported | same names |
| TestParentChildSpanException::test_parent_child_span_exception / test_child_parent_span_exception | ported | same names via `Span::exit` |
| TestTracerConfig::test_default / test_equality | ported | `test_tracer_config_default`, `test_tracer_config_equality` |
| TestTracerProvider::test_tracer_provider_init_default | ported-adapted | `provider_env.rs::test_tracer_provider_init_default` (the mocks are replaced by the real lookups: a bare builder resolves sampler, span limits and resource from the environment, asserted on the results; `_atexit_handler` is n.a.) |
| TestTracerProvider::test_default_tracer_configurator / test_set_tracer_configurator_sets_default_tracer_config_if_configurator_raises / test_rule_based_tracer_configurator / test_rule_based_tracer_configurator_default_when_rules_dont_match | ported | same names |
| TestRandomIdGenerator (3 tests) | ported | `ids::tests` (the `random.getrandbits` mocks become closures feeding the draw loop) |

### `opentelemetry-sdk/tests/trace/test_implementation.py`

| test | status | Rust test / reason |
|---|---|---|
| TestTracerImplementation::test_tracer | ported | `test_tracer` |
| TestTracerImplementation::test_span | n.a. | direct `_Span()` construction |

### `opentelemetry-sdk/tests/trace/test_sampling.py`

| test | status | Rust test / reason |
|---|---|---|
| TestDecision::test_is_recording / test_is_sampled | ported | same names |
| TestSamplingResult::test_ctr | ported (partial) | same name; `MappingProxyType` immutability is Rust ownership |
| TestSampler::test_always_on / test_always_off / test_default_on / test_default_off | ported | same names |
| TestSampler::test_probability_sampler / _zero / _one / _limits | ported | same names (+ `ratio_sampler_validation_and_rounding`, `ratio_sampler_uses_the_low_64_bits`) |
| TestSampler::test_parent_based_explicit_parent_context / _implicit_parent_context | ported | same names (the sampler receives the parent span context; contextvars are the bindings') |
| TestAlwaysRecordSampler::test_get_description / test_record_and_sample_sampling_decision / test_record_only_sampling_decision / test_drop_sampling_decision | ported | `test_always_record_sampler_*` (new in 1.45; the mock root sampler is a fixed-result sampler) |
| (env selection, no upstream test in this file) | added | `env_*` tests in `test_sampling.rs` cover `_get_from_env_or_default` incl. warnings and the unparsable/missing/out-of-range rate fallback |

### other trace tests

| file | status | note |
|---|---|---|
| `tests/trace/test_globals.py` | n.a. | API-level (`set_tracer_provider` warning); RotelPy/RotelConf |
| `tests/trace/test_span_processor.py`, `tests/trace/export/*` | RotelCoreB | processors/exporters |
| `tests/trace/propagation/*` | RotelCoreB | tracecontext propagation |
| `tests/trace/test_sdk_metrics.py` | n.a. | internal SDK metrics (`OTEL_PYTHON_SDK_INTERNAL_METRICS_ENABLED`) not ported |
| `tests/trace/composite_sampler/*` | n.a. | experimental composite samplers not ported |

### `opentelemetry-api/tests/attributes/test_attributes.py` and `opentelemetry-sdk/tests/test_util.py`

| test | status | Rust test / reason |
|---|---|---|
| TestBoundedAttributes::test_clean_attribute_value_with_various_params | ported (partial) | `test_clean_attribute_value_with_various_params` (the non-`str` and no-`str()` key cases belong to the binding: `rustotel_specific/test_attribute_cleaning.py`) |
| TestBoundedAttributes::test_same_key_value_overwritten / test_maxlen_reached / test_immutable / test_deepcopy / test_deepcopy_preserves_immutability / test_wsgi_request_conversion_to_string | ported | same names |
| TestBoundedAttributes::test_invalid_key_not_used | ported (partial) | `test_invalid_key_not_used` (the empty key; other invalid keys reach the core as `Value::Rejected`) |
| TestBoundedAttributes::test_negative_maxlen_not_allowed / test_negative_max_value_len_not_allowed | n.a. | `usize` cannot be negative |
| TestBoundedAttributes::test_base_copy_isolated_and_len_works / test_basic_insertion_update_iteration_and_deletion | ported | same names (iteration order and `dropped`; the base dict is moved in, so the "copy isolated" half is Rust ownership; `del` is not part of the API) |
| TestBoundedAttributes::test_no_deadlock_on_reentrant_logging | n.a. | no lock: a diagnostics handler cannot re-enter a `&mut` borrow |
| TestBoundedList::test_raises / test_from_seq / test_append_no_drop / test_append_drop / test_extend_no_drop / test_extend_drop / test_no_limit / test_deepcopy | ported | `bounded_list_*` in `attributes::tests` (negative size n.a.; IndexError is `None`) |
| (added) | added | `values_are_kept_not_rejected`, `strings_are_truncated_by_characters_at_any_depth`, `a_mapping_entry_with_an_empty_key_is_dropped_with_a_warning`, `items_are_counted_and_every_value_is_stored`, `zero_maxlen_drops_before_validation`, `existing_key_is_reinserted_at_the_end_and_full_evicts_oldest`, `set_items_cleans_and_bounds`, `equality_is_mapping_equality`; in the binding `tests/conformance/rustotel_specific/test_attribute_cleaning.py` compares every entry point against the stock `BoundedAttributes` |

### `opentelemetry-api/tests/trace/test_status.py`, `test_span_context.py`

| test | status | Rust test / reason |
|---|---|---|
| TestStatus::test_constructor / test_description_and_non_error_status | ported | `types::tests` same names |
| TestStatus::test_invalid_description | n.a. | non-`str` description |
| TestSpanContext::test_trace_id_validity / test_span_id_validity | ported (partial) | `types::tests` same names; negative / over-range ids n.a. (bindings map them to 0) |
| TestSpanContext::test_span_context_pickle, TestImmutableSpanContext::* | n.a. | Python object protocol |
