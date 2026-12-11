# rustotel-otlp: port of the OTLP/HTTP trace exporter

Upstream: opentelemetry-python v1.45.3 (`opentelemetry-exporter-otlp-proto-http` 1.45.3, `opentelemetry-exporter-otlp-common` and `opentelemetry-exporter-http-transport` 0.66b3, `opentelemetry-exporter-otlp-proto-grpc` 1.45.3, `opentelemetry-exporter-otlp-proto-common` 1.45.3), `opentelemetry-proto` v1.10.0 (field numbers).
Crate: `crates/rustotel-otlp` (zero dependencies besides `rustotel-core`, `#![forbid(unsafe_code)]`).
Paths below are relative to `exporter/opentelemetry-exporter-otlp-proto-common/src/opentelemetry/exporter/otlp/proto/common/`
(`common`), `exporter/opentelemetry-exporter-otlp-proto-http/src/opentelemetry/exporter/otlp/proto/http/` (`http`),
`exporter/opentelemetry-exporter-otlp-common/src/opentelemetry/exporter/otlp/common/` (`otlp-common`) and
`exporter/opentelemetry-exporter-http-transport/src/opentelemetry/exporter/http/transport/` (`http-transport`).

## Source mapping

| Python file:lines | Rust item | status | intentional deviation + why |
|---|---|---|---|
| `common/_internal/trace_encoder/__init__.py:41-44` `encode_spans` | `encode::encode_export_request` | ported | Python builds protobuf objects and the caller serialises them (`SerializePartialToString`); Rust writes the wire bytes straight into the caller's `Vec<u8>` (appends, never clears). Same bytes (see Evidence). An empty slice appends nothing, exactly like an empty `ExportTraceServiceRequest`. |
| `.../trace_encoder/__init__.py:47-90` `_encode_resource_spans` | `encode::request::{group_spans, put_resource_spans, put_scope_spans}` | ported | Grouping resource -> scope by first appearance, key = Python dict key equality: resource = attributes (order-insensitive) + `schema_url`; scope = name, version, `schema_url` (`None` == `""`), attributes (order-insensitive). `Arc::ptr_eq` short-circuits the common case; when the whole batch shares one resource and one scope no grouping structure is built at all. Python's `sdk_span.instrumentation_scope or None` branch (scope `None`) does not exist: `SpanData.scope` is always present and encodes like Python's `InstrumentationScope(name="")` / `None` (an empty `scope` message, no schema_url). Python dict equality treats `1 == 1.0 == True` as equal values; Rust `Value` equality is type-strict. Both resources/scopes with such values being "equal" but different types is not a case the SDK produces (attribute values keep their type); documented, not emulated. |
| `.../trace_encoder/__init__.py:93-97` `_span_flags` | `encode::span::span_flags` | ported | `0x100 | (0x200 if parent.is_remote)`; never the W3C trace flags. |
| `.../trace_encoder/__init__.py:100-119` `_encode_span` | `encode::span::put_span_body`, `encode_span` | ported | Fields in field-number order; defaults omitted; `status` always emitted; `parent_span_id` omitted without parent; `end_time` `None` omitted; `kind + 1`. `encode_span` (extra) returns the bare `Span` message for tests/benchmarks. |
| `.../trace_encoder/__init__.py:122-136` `_encode_events` | `encode::span::put_event` | ported | Event with empty name/zero time/no attributes is still emitted as an empty element. |
| `.../trace_encoder/__init__.py:139-152` `_encode_links` | `encode::span::put_link` | ported | Link `trace_state` is not encoded (Python never sets it); `flags` always non-zero. |
| `.../trace_encoder/__init__.py:155-162` `_encode_status` | `encode::span::put_status` | ported | Written without back-patching: `message` (field 2) before `code` (field 3), `""`/`None` message omitted. |
| `.../trace_encoder/__init__.py:165-169` `_encode_trace_state` | `encode::span::put_trace_state` | ported | `k=v,k=v`, written straight into the buffer; empty state omitted. |
| `.../trace_encoder/__init__.py:172-175` `_encode_parent_id` | inlined in `put_span_body` | ported | A parent context is always truthy in Python, so `parent_span_id` is emitted whenever `parent` is `Some` (even span id 0: 8 zero bytes). |
| `common/_internal/__init__.py:38-47` `_encode_instrumentation_scope` | `encode::request::put_scope` | ported | name, version, attributes; `dropped_attributes_count` and `schema_url` are not part of the `InstrumentationScope` message Python builds (schema_url goes on `ScopeSpans`). |
| `common/_internal/__init__.py:50-51` `_encode_resource` | `encode::request::put_resource` | ported | attributes only (no dropped count, no entity refs). |
| `common/_internal/__init__.py:54-73` `_encode_value` | `encode::any_value::{Shape, Scalar, put_any_value_field}`, `encode_any_value` | ported | oneof member always emitted even at its default (`false`, `0`, `""`, `0.0`, empty bytes/array); `None` -> empty `AnyValue`; bool before int; `Value::Map` -> `kvlist_value` (Python `Mapping`); `Value::BigInt(digits)` (int outside int64, kept in attributes by the SDK like stock) -> the `ValueError("Value out of range: <n>")` path of `PB2AnyValue(int_value=...)`, also nested in arrays/maps: the whole key is dropped and logged; `Value::Unsupported` -> the `Exception("Invalid type ...")` path (the Rust error text lacks the Python `repr` of the value: only the type name is carried). Both are returned as `encode::EncodeError::{InvalidType, OutOfRange}`, whose `Display` is the Python message. |
| `common/_internal/__init__.py:76-77` `_encode_key_value` | `encode::any_value::put_key_value` | ported | Scalar key/values (the overwhelming majority) have a known size and are written without back-patching. |
| `common/_internal/__init__.py:80-81` `_encode_span_id/_trace_id` | `u64/u128::to_be_bytes` | ported | |
| `common/_internal/__init__.py:88-98` `_encode_attributes` | `encode::encode_attributes`, `any_value::put_attributes` | ported | A value that cannot be encoded (also nested inside an array/map) skips that key only; the partially written bytes are truncated and `diag::error("opentelemetry.exporter.otlp.proto.common._internal", "Failed to encode key <k>: <error>")` is emitted (Python `_logger.exception`). |
| `common/_internal/__init__.py:101-121` `_get_resource_data` | not-ported | n/a | generic helper of the logs/metrics encoders. |
| `http/trace_exporter/__init__.py:100-170` `OTLPSpanExporter.__init__`, `http/_common/__init__.py:125-180` `_resolve_endpoint/_headers/_timeout/_compression` | `config::OtlpConfig::from_env`/`from_lookup`/`merge_headers`, `exporter::OtlpHttpExporter::new` | ported | A variable that is set but empty counts as unset at every level (`os.environ.get(X) or ...`): `TRACES_X`, then `X`, then the default. `TRACES_ENDPOINT` is used as is, else `ENDPOINT` (default `http://localhost:4318`) without one trailing `/` + `/v1/traces`. Headers: `TRACES_HEADERS` else `HEADERS` parsed by `parse_env_headers(liberal=True)` (names lower-cased), explicit `headers=` MERGED over them with lower-cased names (`OtlpConfig::merge_headers`; the Python bindings use it), over the defaults `content-type`/`user-agent`. Timeout: `float()` seconds; an invalid value is the warning `Invalid timeout value %r, using default of 10 seconds` (logger `...http._common`) and 10 s; `timeout=0` and negative values are accepted (a zero timeout: every export fails without a request, with `requests`' own `Attempted to set connect timeout to 0.0, ...` text). Compression: `.lower().strip()`; an unsupported value is the warning `Unsupported compression type: %s` and no compression. `max_request_size` (default 64 MiB) is `OtlpConfig::max_request_size`. Deviations: (1) `https://` endpoint, a missing scheme, an empty endpoint: `Err` at config time (Python: TLS works through `requests`; a missing scheme fails at every POST with `MissingSchema`). (2) `CERTIFICATE`, `CLIENT_CERTIFICATE`, `CLIENT_KEY` (+ `TRACES_` forms): ignored with a warning (`diag::warn`, logger `opentelemetry.exporter.otlp.proto.http.trace_exporter`) because TLS is out of scope. (3) A timeout `float()` accepts but nothing can wait on (`nan`, `inf`) is treated as an invalid one (warning + 10 s); Python lets every export fail with a `requests` error. (4) Session/credential-provider entry points (`_load_session_from_envvar`, `OTEL_PYTHON_EXPORTER_OTLP_HTTP_*_CREDENTIAL_PROVIDER`), the `session`/`_transport` arguments, `requests` proxy variables (`HTTP_PROXY`, `NO_PROXY`), `.netrc`, redirects: not supported (no `requests`; a 3xx is a success and is not followed, as with `allow_redirects=False`). (5) Internal exporter metrics (`create_exporter_metrics`, `OTEL_PYTHON_SDK_INTERNAL_METRICS_ENABLED`, `meter_provider`): not ported (metrics stay on the stock SDK). (6) Every error is a `config::ConfigError` (`Display` carries the Python message where there is one). `OtlpConfig::validate`, run by `from_lookup` and `OtlpHttpExporter::new`, also rejects at configuration time what `requests` rejects at the first POST: header names that are not HTTP tokens, header values with CR/LF/NUL (also when they arrive percent-encoded through `OTEL_EXPORTER_OTLP_HEADERS`), a space or control character in the URL host. |
| `http/__init__.py:66-75` `_OTLP_HTTP_HEADERS`, `Compression`; `otlp-common/http.py:78-94` `Compression`, `:113-137` `_OTLPHTTPClient.__init__` | `exporter::headers::header_block`, `config::Compression` | ported | The request headers are the dict of `_resolve_headers` (`content-type: application/x-protobuf`, `user-agent`, then the environment's, then the explicit ones, a later one replacing an earlier one case-insensitively) plus `Content-Encoding: gzip|deflate` only when the compression is set and no header of that name is present; they are merged over the `requests` session defaults (`User-Agent`, `Accept-Encoding`, `Accept`, `Connection: keep-alive`), which keep their position, so the block is `Host`, the four defaults (`User-Agent` replaced by the exporter's), `content-type`, the configured headers, `Content-Encoding`. `User-Agent` = `rustotel/<version>` (Python: `OTel-OTLP-Exporter-Python/<version>`). Header names/values are validated by `OtlpConfig::validate` (`requests` raises `InvalidHeader` at POST). `user:pass@` in the URL becomes `Authorization: Basic` like `requests` unless a header of that name is configured. |
| `otlp-common/http.py:152-175` `_OTLPHTTPClient._submit`, `http-transport/_requests.py:81-110` `RequestsHTTPTransport.request`, `:25-37` `is_connection_error` | `exporter::retry::Sender::submit`, `exporter::http::{Post, Transport}` | ported | One POST with `deadline - now` as its timeout; after a connection error that leaves time (`deadline - now > 0`) exactly one immediate repeat with the REMAINING time (1.44 gave each of the two POSTs the full timeout), then the error stands. Connection errors are `ConnectionError`, `ConnectTimeout`, `ReadTimeout`, `Timeout`, `SSLError`, `ProxyError`: here connect failure / connect timeout / reset or EOF before a response / malformed status line (`ErrorKind::Connection`) and read or write timeouts, also while reading the body (`ErrorKind::Timeout`); errors while parsing a response (oversized, too many headers, bad chunk) are `ErrorKind::Other` = any other exception: not retried (TLS and proxy errors cannot occur). `urllib3`'s pre-flight `is_connection_dropped` is reproduced with a non-blocking `peek` of the idle keep-alive socket. gzip/deflate is applied once per `export` instead of once per attempt (same payload, saves CPU; Python re-compresses on every retry). A zero remaining timeout is refused before anything is sent (`ValueError` of `requests`, not a connection error). |
| `otlp-common/http.py:178-238` `_OTLPHTTPClient.export`, `http/trace_exporter/__init__.py:172-208` `OTLPSpanExporter.export` | `exporter::OtlpHttpExporter::export` / `export_serialized` / `deliver`, `exporter::retry::Sender::send` | ported | `_MAX_RETRIES = 6`; `backoff = 2**n * uniform(1 - jitter, 1 + jitter)` with `jitter = 0.2` (xorshift64* seeded from `entropy::random_bytes`, reseeded by `after_fork_child` like Python reseeds `random` at fork); overall deadline `timeout` from the start of `export`; give up when `retry + 1 == 6`, when the backoff exceeds `deadline - now` (signed: a passed deadline is negative, a `Retry-After: 0` does not fit it) or on shutdown; a `Retry-After` on a retryable status replaces the backoff. Success is `200 <= status < 400`. The same log messages with `kind = spans`: `Failed to export spans batch code: %s, reason: %s` (`reason` = the HTTP reason phrase, else the error text, else `unknown`), `Failed to export spans batch due to timeout, max retries or shutdown.`, `Transient error %s encountered while exporting spans batch, retrying in %.2fs.`, `Shutdown in progress, aborting retry.` (the loop then ends in a failure without a status), `Exporter already shutdown, ignoring batch`; logger `opentelemetry.exporter.otlp.proto.http.trace_exporter`. A batch whose serialized size (before compression) exceeds `max_request_size` (`> 0`) is dropped with the warning `Dropping span batch: serialized size %d bytes exceeds max_request_size %d bytes.` and `Failure`, before anything is compressed or sent. Encoding cannot fail per batch (`Failed to encode span batch` has no counterpart). `reason` for a transport error is the Rust error text. Jitter: xorshift64* seeded from `std`'s per-process `RandomState` (no `rand`). Backoff sleep is a `Condvar` wait on the shutdown signal (`threading.Event.wait`). The retry loop is generic over the transport and the clock (`exporter::retry::{Post, Clock}`) so `src/exporter/retry/tests.rs` can run the upstream `test_http_client.py` scenarios on a manual clock. |
| `otlp-common/http.py:34-46` `_RETRYABLE_STATUS_CODES`, `_is_retryable` | `exporter::retry::is_retryable` | ported | **Retryable = 429, 502, 503, 504** (1.44: 408 and every 5xx; 408, 500, 501 and 505+ are no longer retried). A status code present decides alone; only without one is the error classified (`is_connection_error`). |
| `otlp-common/http.py:49-75` `_extract_retry_after` | `exporter::retry_after::extract_retry_after` | ported | `Retry-After` of a retryable response (repeated headers joined with `, ` like `requests`' header mapping): `float()` seconds (negative = 0; `nan`/`inf` = ignored), else an HTTP-date through `email.utils.parsedate_to_datetime` (its lenient `_parsedate_tz` is ported as is: RFC 1123/850/asctime spellings, zone names and numeric offsets, a date without a zone is UTC; values `datetime` rejects are ignored; the relative delay is never negative), else ignored. The delay replaces the computed backoff and is still subject to the remaining-deadline check. Python raises `OverflowError` out of `export` for a year beyond `int`; here it is an unusable date. |
| `http/_common/__init__.py:53-70` `RequestPayloadTooLargeError`, `_is_request_too_large` | `exporter::OtlpHttpExporter::deliver` | ported | `0 < max_request_size < len(serialized)`, measured before compression; the metric attribute `error.type` has no counterpart. |
| `http/trace_exporter/__init__.py:210-215` `shutdown`, `otlp-common/http.py:241-248` `_OTLPHTTPClient.shutdown` | `SpanExporter::shutdown` + `ShutdownHandle::signal` | ported | `shutdown(&mut self)` cannot run while another thread is inside `export(&mut self)`; `shutdown_handle()` returns a clonable `ShutdownHandle` whose `signal()` flips the same flag and wakes the retry sleep from any thread (the python test `test_shutdown_interrupts_retry_backoff`). Closing the session = dropping the connection. Second call warns `Exporter already shutdown, ignoring call`. |
| `http/trace_exporter/__init__.py:217-219` `force_flush` | none | not-ported | Python returns `True` (nothing buffered); `SpanExporter` has no `force_flush` in the Rust core (no processor calls it). |
| `otlp-common/http.py:78-94` `Compression.from_str`, `http/_common/__init__.py:168-179` `_resolve_compression` | `config::Compression::from_str`, `config::resolve_compression` | ported | `.lower().strip()`; `none`, `gzip`, `deflate` (`Compression::Deflate`: a zlib stream `78 9c` + DEFLATE + Adler-32, `Content-Encoding: deflate`, like Python's `zlib.compress`); anything else is `Err` from `FromStr` and, from the environment, the warning `Unsupported compression type: %s` and no compression. |
| `http/_common/__init__.py:125-135` `_resolve_endpoint` (path part) | `config::append_trace_path` | ported | `base.removesuffix('/') + '/v1/traces'`. |
| `opentelemetry-api/.../util/re.py:58-105` `parse_env_headers` (+ regexes 11-46) | `config::parse_env_headers` | ported | Hand-written matcher for the same regexes (no `regex`), `liberal=True` as the exporter calls it, percent-decoding like `urllib.parse.unquote` (`rustotel_core::resource::detectors::unquote`), later duplicate wins on the first position (dict), warnings with the original logger name `opentelemetry.util.re`. |
| (requests/urllib3: HTTP client) | `exporter::http::{Post, transport::Transport, connection::Conn, response::read_response}`, `endpoint::Endpoint` | not-ported-as-is | Minimal HTTP/1.1 client on `std::net::TcpStream`: keep-alive, `Content-Length`/chunked (extensions + trailers)/close-delimited bodies, interim `1xx`, `204/304`, HTTP/1.0 responses, `Connection: close`, `TCP_NODELAY`. Only plain `http://`; no TLS, no proxies, no redirects, no cookies, no response decompression (the body is drained and discarded; only the status, the reason phrase and the `Retry-After` header are kept). DNS resolution (`getaddrinfo`) has no timeout (std offers none). One deadline per attempt covers connect (per resolved address, with the time left), request write and response read: every blocking call is given what is left, so a server dripping bytes cannot hold an export past `timeout` (`requests` applies its read timeout per socket read). Hard limits on what a server controls: 64 KiB per head line, 200 headers or trailers, 16 MiB of response body (declared by `Content-Length`/chunk sizes or received until close; exceeding it is a non-retried error), chunk sizes must be plain hex digits fitting a `u64` (no sign, no whitespace). |
| (no Python counterpart) | `gzip::{Gzip, gzip_compress, zlib_compress, gzip_stored, crc32, adler32}` | new | See "gzip decision"; the same DEFLATE core is wrapped as gzip (RFC 1952) or zlib (RFC 1950, `Compression::Deflate`). |

## gzip decision

`OTEL_EXPORTER_OTLP_COMPRESSION=gzip|deflate` must work without a compression dependency, so `gzip.rs` implements:

* CRC-32 (slicing-by-8, const-built tables),
* DEFLATE: LZ77 with 3-byte hash chains (32 KiB window, chain depth 48, lazy matching, nice length 128), encoded with the **fixed Huffman code** of RFC 1951 3.2.6 in one final block; if that output is larger than stored blocks, stored blocks (RFC 1951 3.2.4) are used instead (never expands by more than 5 bytes per 64 KiB + 18 bytes of gzip framing),
* gzip framing (mtime 0, OS 255) for `gzip`; zlib framing (`78 9c` header, big-endian Adler-32 with the NMAX=5552 block trick) for `deflate`: both wrap the same DEFLATE core, so sizes/CPU are identical up to the 6 vs 18 framing bytes.

Measured (release build, pinned cores 20-23, same inputs, byte sizes of the complete gzip member):

| payload (golden fixture) | raw | stored | rustotel gzip | python `gzip` level 9 (what the exporter uses) | zlib level 6 | zlib level 1 |
|---|---|---|---|---|---|---|
| `server_span` (40 spans, production shape) | 18765 | 18788 | **2009 B (x9.34)**, 118 us | 1882 B (x9.97), 126 us | 1869 B, 104 us | 2062 B, 41 us |
| `big_batch` (1500 spans, repetitive) | 230515 | 230553 | **52592 B (x4.38)**, 7.97 ms (29 MB/s) | 42775 B (x5.39), 19.9 ms (12 MB/s) | 43876 B, 5.7 ms | 47908 B, 0.9 ms |
| `big_batch_grouped` | 107370 | 107398 | 25396 B (x4.23), 2.87 ms | 21734 B (x4.94), 8.6 ms | 22340 B, 2.5 ms | 22977 B, 0.45 ms |
| `exception_event` | 2935 | 2958 | 323 B (x9.09), 15 us | 323 B (x9.09), 19 us | 311 B | 321 B |

Decision: **zero-dependency LZ77 + fixed Huffman is the default and the only implementation.** On production-shaped batches the output is 6% larger than Python's level 9 at the same CPU cost; on highly repetitive synthetic batches 23% larger but 2.4x faster than Python's level 9. A dynamic-Huffman block would close most of the size gap but costs a second encoder (histograms, code-length tree, ~250 lines) for a feature that is off by default; it can be added later behind the same `Gzip::compress` API without touching callers. Alternative **`flate2` + `miniz_oxide` rejected**: two more crates in the supply chain of a component whose stated constraint is exact-pinned, minimal dependencies, for a 6-23% size gain on an opt-in setting. Correctness of the streams is verified by decoding gzip with Python's `gzip.decompress` and `zlib.decompressobj(31)` and deflate with `zlib.decompress` / `zlib.decompressobj()` (tests/gzip.rs: 640+ inputs incl. every run length 1..600, matches at distance 32766..32769 and 40000, overlapping copies at distances 1..8, incompressible data, the golden fixtures; the CRC-32 against a bytewise reference).

Reproduce: `cargo test --release -p rustotel-otlp --test gzip -- --ignored --nocapture gzip_numbers`; the Python side is `zlib.compress`/`gzip.compress(data, 9)` on the same `.bin` fixtures.

## Encoder performance (release, cores 20-23; Python = stock `encode_spans(...).SerializePartialToString()` on the same spans)

| batch | bytes | rustotel | python 1.44 (encoder unchanged in 1.45.3) |
|---|---|---|---|
| `server_span` (40 spans) | 18765 | 8.3 us (0.21 us/span, 2.3 GB/s) | 1336 us (33 us/span) |
| `big_batch` (1500 spans, one resource/scope) | 230515 | 128 us (0.09 us/span, 1.8 GB/s) | 30274 us (20 us/span) |
| `fuzz_1` (300 spans, 3 resources x 3 scopes, events/links) | 251638 | 99 us (0.33 us/span, 2.5 GB/s) | 12518 us (42 us/span) |

Strategy: one `Vec<u8>` (reserved up front), length prefixes reserved with a width guessed from the expected size and back-patched on `close` (the body is shifted only when the guess was wrong: spans reserve 2 bytes, key/values and links 1), leaf messages whose size is computable (`KeyValue` with a scalar value, `Status`, trace state) are written directly without back-patching, `Arc::ptr_eq` fast paths for resource/scope equality. Reproduce with `cargo test --release -p rustotel-otlp --test golden -- --ignored --nocapture encode_numbers`.

## Evidence of byte identity

`tests/golden/gen_golden.py` builds every scenario with the real SDK objects (1.44.0 when written; rerun under 1.45.3 it writes the same 62 files byte for byte: the encoder did not change) (`ReadableSpan`, `_Span`, `Resource`, `InstrumentationScope`, `BoundedAttributes`...), serialises with `encode_spans(...).SerializePartialToString()` and writes `tests/golden/<scenario>.bin` (checked in). `tests/golden.rs` rebuilds each scenario by hand as `SpanData` and asserts byte equality:

* 19 hand-written scenarios (incl. `bigint_attributes`: ints 2**70, -2**70, 2**63, -2**63-1 and `[1, 2**64]` in span/event/link/resource/scope attributes next to normal ones and the int64 extremes: python skips those keys, the Rust log lines `Failed to encode key <k>: Value out of range: <n>` are asserted): the upstream exhaustive 6-span request (`test_encode_spans`), empty request, minimal span, un-ended/zero-time spans, all 5 kinds x 7 statuses, every attribute value kind (strings at the 127/128 byte varint boundary, unicode, bool/int/float edge values incl. `i64::MIN/MAX`, `-0.0`, `inf`, `NaN`, arrays of every type, empty array, `None` elements) in span/event/link/resource/scope attributes, trace state and id extremes, local/remote parent and link flags, dropped attribute/event/link counts, an exception event with a 3 KB stack trace, resource/scope grouping (interleaved, equal-but-differently-ordered attributes, same attributes with different `schema_url`), scope/resource variants, a 70 KB attribute + 20 KB span name (3-byte length prefixes), a 1500-span batch (3-byte scope length), a grouped 700-span batch, and the production-shaped asgi SERVER + sqlalchemy CLIENT batch;
* 3 seeded pseudo-random batches of 300 spans each (`fuzz_1..3`, same LCG in Python and Rust): random names up to 16.4 KB, ids, parents, kinds, statuses, 0-7 attributes of 9 kinds, events, links, trace state, 3x3 resource/scope pool;
* raw encoder inputs the SDK would have cleaned away (nested sequences, mappings, `None`, bytes, empty key): `attrs_uncleaned.bin`, 36 per-value `AnyValue` fixtures (`any_*.bin`), unsupported values skipped (`attr_error_skips_key.bin`, `attrs_unsupported_nested.bin`).

Total: 22 span-batch fixtures + 40 attribute fixtures (62 `.bin` files, 1.4 MB), 28 tests in `tests/golden.rs` (+1 ignored benchmark), all green.

## unsafe

None: `#![forbid(unsafe_code)]` in `lib.rs`.

## Known limits

* Plain `http://` only (no TLS, no proxy variables, no redirects).
* No HTTP/2, no response body inspection (`partial_success` of the response is ignored, as in Python).
* A DNS lookup is not time-bounded.
* Python str values with lone surrogates raise inside protobuf (key skipped by `_encode_attributes`); Rust `String` cannot hold them, the bindings must decide how to map them (they cannot reach the encoder).

## Tests

Classification of the upstream tests this crate is responsible for.

`exporter/opentelemetry-exporter-otlp-proto-common/tests/test_trace_encoder.py`

| upstream test | status | Rust |
|---|---|---|
| `TestOTLPTraceEncoder::test_encode_spans` | ported | `tests/golden.rs::test_encode_spans` (golden bytes from the real encoder, same 6 spans) |
| `TestOTLPTraceEncoder::test_encode_status_code_translations` | ported | `tests/golden.rs::test_encode_status_code_translations` (+ `kinds_and_statuses` golden) |
| `get_exhaustive_otel_span_list` / `get_exhaustive_test_spans` helpers | ported | `exhaustive_spans()` in `tests/golden.rs`, `exhaustive()` in `gen_golden.py` |

`exporter/opentelemetry-exporter-otlp-proto-common/tests/test_attribute_encoder.py`

| upstream test | status | Rust |
|---|---|---|
| `test_encode_attributes_all_kinds` | ported | `tests/golden.rs::test_encode_attributes_all_kinds` (bytes of the repeated `KeyValue`, golden `attr_all_kinds.bin`) |
| `test_encode_attributes_error_logs_key` | ported | `tests/golden.rs::test_encode_attributes_error_logs_key` (golden `attr_error_skips_key.bin`, error logged once with the key, logger name checked) |

`exporter/opentelemetry-exporter-otlp-proto-common/tests/` other files

| upstream file | status | reason |
|---|---|---|
| `test_exporter_metrics.py` | not-applicable | internal exporter metrics are not ported (metrics stay on the stock SDK) |
| `test_log_encoder.py`, `test_metrics_encoder.py` | not-applicable | logs/metrics encoders: out of scope (trace-only port) |

`exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py` (1.45.3 rewrote the file onto `mocket`; the tests of 1.44 for the environment variables moved to `test_common.py`)

| upstream test | status | Rust / pytest |
|---|---|---|
| `test_max_request_size_default` | ported | `tests/exporter.rs::test_max_request_size_default`; pytest `test_max_request_size_default` (a normal batch is sent: the default is not observable) |
| `test_oversized_payload_dropped_before_send`, `test_max_request_size_zero_disables`, `test_negative_max_request_size_disables_limit`, `test_oversized_payload_measured_before_compression` | ported | `tests/exporter.rs` (same names; log text asserted) and pytest (same names) |
| `test_oversized_payload_records_failure_metric` | not-applicable | internal exporter metrics not ported |
| `test_default_transport_is_requests`, `test_session_uses_requests_transport`, `test_credential_provider_uses_requests`, `test_entrypoint_wrong_type_raises`, `test_entrypoint_missing_raises`, `test_custom_transport`, `test_certificate_args` | not-applicable | `requests` session, credential provider, pluggable transport, TLS files: no counterpart (plain `http://`) |
| `test_compression_dual_enum_acceptance` | ported (pytest) | both `Compression` enums are accepted by `rustotel.OTLPSpanExporter(compression=)` |
| `test_compression_options` | ported | `tests/exporter.rs::test_compression_options` (decoded with Python's `gzip`/`zlib`), pytest `test_compression_options` |
| `test_export_single_span`, `test_export_spans_different_resources` | ported (pytest) | the request a sink receives (path, one `ResourceSpans` per resource) |
| `test_default_endpoint_and_headers` | ported | `tests/exporter.rs::test_default_endpoint_and_headers` (`User-Agent` is `rustotel/<ver>`), pytest (needs port 4318, skipped when busy) |
| `test_custom_endpoint`, `test_custom_headers` | ported | `tests/exporter.rs` (constructor form), `config::tests::test_resolve_endpoint`/`test_resolve_headers` (environment), pytest (all three forms on the wire) |
| `test_configuration_precedence` | ported | `config::tests::test_configuration_precedence` (the resolved config), pytest (endpoint, headers and compression on the wire; the timeout is not observable) |
| `test_export_retryable_status_codes` | ported | `tests/exporter.rs` (real 0.8-1.2 s backoff), pytest |
| `test_export_non_retryable_status_codes` | ported | `tests/exporter.rs` (400, 401, 403, 404, 408, 413, 500, 501), pytest |
| `test_export_max_retries` | ported (unit) | `exporter::retry::tests::test_export_exhausts_max_retries` on the manual clock (6 attempts, waits 1, 2, 4, 8, 16: 31 s of real time otherwise) |
| `test_export_retry_after_header`, `test_export_retry_after_header_http_date` | ported | `tests/exporter.rs` (a 1 s delay; a date in the past and one in the far future), pytest, exact delays in `exporter::retry::tests` and `exporter::retry_after::tests` |
| `test_export_connection_error` | ported | `tests/exporter.rs` (first connection dropped after the request: re-POST at once), pytest |
| `test_shutdown_interrupts_retry_backoff` | ported (Rust) | `tests/exporter.rs` via `ShutdownHandle::signal()` from another thread, both log messages in order, `< 0.5 s` (pytest: not applicable, the native exporter has no `shutdown()`) |
| `test_exporter_metrics_disabled_by_default`, `test_retry_timeout_records_metrics`, `test_export_connection_error_records_metrics` | not-applicable (flow ported) | internal exporter metrics not ported; the retry flows are `tests/exporter.rs::test_retry_timeout_records_metrics` (503 twice in 1.5 s: exactly 2 requests, `0.75 < elapsed < 1.25`), `exporter::retry::tests::connection_errors_exhaust_the_retries` and the pytest `test_retry_timeout_records_metrics` |
| `test_export_after_shutdown`, `test_shutdown_idempotent` | ported (Rust) | `tests/exporter.rs::test_export_after_shutdown` |
| `test_shutdown_closes_transport`, `test_force_flush`, `test_export_encoding_failure` | not-applicable | no transport object, no `force_flush` on the native exporter, the encoder cannot fail per batch |
| `assert_standard_metric_attrs` | not-applicable | internal metrics |

`exporter/opentelemetry-exporter-otlp-proto-http/tests/test_common.py`

| upstream test | status | Rust / pytest |
|---|---|---|
| `TestResolveCommon::test_resolve_endpoint`, `test_resolve_headers`, `test_resolve_timeout`, `test_resolve_compression` | ported | `config::tests::{test_resolve_endpoint, test_resolve_headers, test_resolve_timeout, test_resolve_compression}` (the metrics/logs paths and the default headers aside: those are `exporter::headers::tests`), pytest `TestResolveCommon` on the wire and in the warnings |
| `TestResolveCommon::test_normalize_compression`, `TestBuildTransport::*`, `TestLoadSessionFromEnvvar::*` | not-applicable | stock enum normaliser, `requests` transport and session loading |

`exporter/opentelemetry-exporter-otlp-common/tests/test_http_client.py` (the retry client; here `exporter::retry::Sender` over a scripted `Post` transport and a manual `Clock`, `src/exporter/retry/tests.rs`)

| upstream test | status | Rust |
|---|---|---|
| `test_export_success_status_codes` | ported | `tests/exporter.rs::test_export_success_status_codes` (real responses incl. a 302 that is not followed), `retry::tests::test_export_success_status_codes` |
| `test_export_request_arguments`, `test_export_retryable_status_codes`, `test_export_connection_errors`, `test_export_non_retryable_errors`, `test_export_with_shutdown`, `test_shutdown_closes_transport`, `test_export_timeout_decreases_per_retry`, `test_export_backoff_exhausts_remaining_timeout`, `test_export_exhausts_max_retries`, `test_export_connection_error_gets_reduced_timeout` | ported | `retry::tests` (same names; the logs are asserted; `test_export_request_arguments` checks the body and the timeout, headers and URL belong to the transport) |
| `test_export_compresses_payload` | ported | `tests/exporter.rs::test_compression_options` (compression is applied by the exporter before the sender) |
| `test_export_retry_after_header_used_as_backoff`, `test_export_retry_after_header_exhausts_timeout`, `test_export_retry_after_http_date`, `test_export_retry_after_http_date_in_past`, `test_export_retry_after_malformed` | ported | `retry::tests` (same names) |
| `test_extract_retry_after_edge_cases` | ported | `exporter::retry_after::tests::delay_seconds_follow_python_float`; the HTTP-date forms are checked against values computed by Python 3.12's `parsedate_to_datetime` (`http_dates_match_parsedate_to_datetime`) |

`exporter/opentelemetry-exporter-http-transport/tests/*` (`test_requests_transport.py`, `test_urllib3_transport.py`, `test_load_transport.py`): not-applicable, they test the stock `requests`/`urllib3` transports and the transport loader. The Rust transport is covered by `exporter::http::response::tests` and `tests/exporter.rs` (framing, keep-alive, stale connections, timeouts).

`opentelemetry-api/tests/util/test_re.py`

| upstream test | status | Rust |
|---|---|---|
| `TestParseHeaders::test_parse_env_headers` | ported | `config::tests::test_parse_env_headers` (all 16 cases, warning text and logger) |
| `TestParseHeaders::test_parse_env_headers_liberal` | ported | `config::tests::test_parse_env_headers_liberal` (all 17 cases) |

Rust-only tests (no upstream counterpart): `tests/golden.rs` (scenarios above, `any_value_*`, `encode_appends_to_existing_buffer`, `unsupported_values_nested_are_skipped_whole`, `attributes_the_sdk_would_have_cleaned`, `fuzz_batches_are_byte_identical`), `tests/gzip.rs` (python-verified gzip and zlib streams, CRC-32/Adler-32 references, stored fallback), `tests/exporter.rs::deflate_body_is_a_zlib_stream_decoded_by_python`, `tests/exporter.rs` (keep-alive reuse, stale keep-alive replacement, immediate re-POST, `Connection: close`, HTTP/1.0, chunked/length/close-delimited/interim/204 responses, retry-after joined headers, a read timeout that used the deadline, a zero timeout, custom header override, `user:pass@` and query string, gzip body decoded by Python, 240 KB body, empty batch, `after_fork_child`, concurrent exporters, double shutdown), `config::tests` (certificates ignored, python `float`/`repr` rules, header merging), `exporter::retry::tests` (a read timeout is a connection error, shutdown during the wait), `exporter::retry_after::tests`, `encode::wire::tests` (varint and length-prefix back-patching at the 127/16383/2097151 byte boundaries for every width guess), `endpoint::tests` (URL parsing, base64, host header-injection rejection), `exporter::headers::tests` (header precedence and order, configured `Content-Encoding`/`Authorization`), `exporter::http::response::tests` (framing, oversized/malformed chunk sizes, endless and dripping bodies, header floods), and `config::tests::header_injection_is_rejected_at_config_time`.

## OTLP/gRPC exporter (`crates/rustotel-otlp/src/grpc/`)

Environment for production: `OTEL_PYTHON_CONFIGURATOR=rustotel`, `OTEL_PYTHON_TRACER_PROVIDER=rustotel`,
`OTEL_EXPORTER_OTLP_PROTOCOL=grpc`, `OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4317`.

Pins read for this port: opentelemetry-python v1.45.3 (`exporter/opentelemetry-exporter-otlp-proto-grpc`:
`exporter.py:197-523` mixin and `_export`, `trace_exporter/__init__.py:70-149`, tests `test_otlp_exporter_mixin.py`,
`test_otlp_trace_exporter.py`); RFC 7541 (Appendix A and B tables transcribed by script from the RFC text, Appendix C
vectors in `hpack/tests.rs`); RFC 9113; grpc/grpc `doc/PROTOCOL-HTTP2.md` (last change `cf61c7d6`); grpc-go `973d5ac8`
(`internal/transport/http_util.go` status tables, `http2_client.go` header handling); hyperium/h2 `025dae27` and
no-std-rs/micro-h2 `e433e421` (MIT OR Apache-2.0) as prior art for the sans-IO split and flow control; no code taken.

| Rust | Upstream | Deviation |
|---|---|---|
| `grpc/config.rs` | `exporter.py:197-523` (constructor), `trace_exporter/__init__.py:70-149` | TLS is `ConfigError::Unsupported` (the caller falls back to the stock exporter); a non-positive timeout is an error (the stock exporter treats `0` as unset and lets a negative one fail every export with `DEADLINE_EXCEEDED`); invalid metadata is rejected at configuration time |
| `grpc/exporter.rs` | `exporter.py:355-480` (`_export`), `shutdown` | the first `UNAVAILABLE` drops the connection and the next attempt opens a new one (the stock exporter closes and re-creates the channel; `logger.debug` lines not ported); `RetryInfo` is read from the `google.rpc.retryinfo-bin` trailer only, an empty one is a zero delay; `partial_success` is not logged (the stock exporter ignores the response body); the exporter's logger drops a record equal to the previous one (level, message template, 20 s window) like the stock `DuplicateFilter`, per exporter instead of per process, so of the repeated transient-error warnings of one export only the first is logged; a negative `RetryInfo` delay is clamped to zero (`Event.wait` of a negative number returns at once, same effect) |
| `grpc/client.rs`, `grpc/status.rs` | PROTOCOL-HTTP2.md, grpc-go `http_util.go` | one immediate replay on a fresh connection when a reused connection fails before the call completes; responses must be uncompressed (`grpc-accept-encoding: identity`) |
| `grpc/conn.rs`, `frame.rs`, `hpack/`, `huffman.rs` | RFC 9113, RFC 7541 | one stream at a time; frames are always <= 16384 bytes; the request encoder never writes to the peer's dynamic table; every peer-controlled size is bounded |

Verification: unit tests in the modules, `tests/grpc_interop.rs` (29 scenarios against a grpcio server and a python-h2
server), binding tests. gRPC interop with grpc-go itself is NOT verified: no Go toolchain is installed on the build host.

### Upstream gRPC exporter tests (opentelemetry-python 1.45.3, `exporter/opentelemetry-exporter-otlp-proto-grpc/tests`)

CONFORMANCE.md counts the Python SDK suites only: the gRPC exporter's tests are not in its inventory. They are Rust tests;
the upstream ones that apply are ported as follows (the metrics, logs, credential-provider entry-point and `meter_provider`
tests have no counterpart: those features are out of scope). Between 1.44.0 and 1.45.3 the gRPC package changed only the
self-metrics call and the timing tolerances of `test_retry_info_is_respected` and `test_timeout_set_correctly` (and the
assertion of the latter on the log line became `error code: StatusCode.DEADLINE_EXCEEDED`); the retry logic is identical, and the
deviations of the 1.44 port that were not needed (channel reset, `RetryInfo` source, `partial_success`, duplicate filter) are gone.

| Upstream test | Rust test |
|---|---|
| `test_otlp_exporter_endpoint` | `grpc::config::tests::endpoint_and_insecure_decide_the_channel` (9 cases) |
| `test_environ_to_compression`, compression env/kwarg/precedence tests | `grpc::config::tests::only_gzip_is_a_compression_value`, `environment_variables_with_traces_precedence` |
| `test_env_variables`, `test_otlp_headers_from_env`, `test_otlp_insecure_from_env` | `grpc::config::tests::{environment_variables_with_traces_precedence, the_general_variables_apply_without_the_traces_ones, empty_and_zero_traces_values_fall_through}` |
| `test_retryable_error_codes_initialization_from_env` | `grpc::config::tests::retryable_codes_come_from_the_environment` |
| `test_retry_info_is_respected` | `tests/grpc_interop.rs::retry_info_sets_the_backoff` (trailer), `retry_info_in_the_status_details_is_ignored` |
| `test_retryable_error_codes_custom` | `tests/grpc_interop.rs::the_retryable_codes_are_configurable` |
| `test_retry_not_made_if_would_exceed_timeout` | `tests/grpc_interop.rs::a_retry_that_would_overrun_the_deadline_is_not_made` |
| `test_timeout_set_correctly` | `tests/grpc_interop.rs::a_slow_server_hits_the_deadline` (same log line) |
| `test_permanent_failure` | `tests/grpc_interop.rs::a_code_that_is_not_retryable_fails_at_once` |
| `test_shutdown`, `test_shutdown_interrupts_export_retry_backoff`, `test_export_over_closed_grpc_channel` | `tests/grpc_interop.rs::{nothing_is_exported_after_shutdown, shutdown_wakes_a_sleeping_backoff}` |
| `test_unavailable_reconnects` | `tests/grpc_interop.rs::the_first_unavailable_answer_replaces_the_connection` (distinct client addresses seen by grpcio), `a_killed_and_restarted_server_is_reached_again_without_waiting`, `an_idle_connection_cut_by_the_network_is_replaced` |
| `test_translate_spans*` (encoding) | covered byte for byte by `tests/golden.rs` against the stock encoder |

Rust gRPC tests: 88 unit tests in `src/grpc/`, 34 interop tests in `tests/grpc_interop.rs` (23 against grpcio, 8 against python-h2, 3 against transport-level
misbehaving raw servers).
