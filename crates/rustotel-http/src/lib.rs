// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! `rustotel-http`: the part of the ASGI, FastAPI and Starlette server instrumentations of
//! `opentelemetry-python-contrib` (0.66b3) that does not touch Python objects.
//!
//! Everything here is pure: plain Rust structs in, attribute lists and decisions out. The
//! `PyO3` glue turns an ASGI scope into a [`RequestView`] and the results into span attributes.
//! The stock Python code is the oracle; every function says which stock function it mirrors and
//! `tests/golden/gen.py` regenerates the golden data by running that stock code.
//!
//! | module | mirrors |
//! |---|---|
//! | [`semconv`] | `_StabilityMode`, `_report_old`, `_report_new`, `_get_schema_url`, `_OpenTelemetrySemanticConventionStability._initialize` (HTTP signal), the attribute-key constants |
//! | [`attrs`] | the insertion-ordered `dict` the stock code builds |
//! | [`method`] | `sanitize_method` |
//! | [`request`] | `get_host_port_url_tuple`, `collect_request_attributes` and the `_set_http_*` helpers |
//! | [`redact`] | `redact_query_string` and the decision whether `redact_url` can change a URL |
//! | [`user_agent`] | `detect_synthetic_user_agent` |
//! | [`status`] | `set_status_code`, `_set_status`, `http_status_to_status_code`, `int()` of the content length |
//! | [`span_name`] | `get_default_span_details` of asgi, fastapi and starlette |
//! | [`headers`] | `SanitizeValue`, `normalise_*_header_name` and the header-capture regex matching |
//! | [`exclude`] | `ExcludeList`, `parse_excluded_urls` |
//! | [`route`] | an index over Starlette route prefixes (no stock equivalent; replaces the linear scan) |
//! | [`metrics`] | `_filter_semconv_duration_attrs`, `_filter_semconv_active_request_count_attr` and the attribute-key lists |
//! | [`response`] | the span-ending condition at the end of `otel_send` |
//! | [`pystr`] | the Python `str` semantics the above rely on (`strip`, `urllib.parse.unquote`) |
//!
//! # Simple patterns
//!
//! The stock code compiles user supplied comma lists with `re`. A Rust port without a regex
//! engine cannot honour arbitrary regexes, so [`NamePatterns::compile`] and
//! [`Excluder::compile`] accept only *simple* patterns and return `None` otherwise; the caller
//! then falls back to Python `re`. A pattern is simple when it is an optional leading `.*`, then
//! a possibly empty run of literal characters, then an optional trailing `.*`. A literal
//! character is printable ASCII (`0x20..=0x7e`) that is not one of the regex metacharacters
//! `. ^ $ * + ? { } [ ] \ | ( )`. Because header names are matched with `re.IGNORECASE`, which
//! folds Unicode, and `.` never matches a newline, the name matchers must only be used on names
//! for which [`headers::is_matchable`] holds.

#![forbid(unsafe_code)]
#![warn(
    missing_docs,
    unreachable_pub,
    missing_debug_implementations,
    rust_2018_idioms,
    unused_qualifications,
    trivial_casts
)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::missing_errors_doc,
    reason = "the only error is the caller's own redaction error, documented on the type parameter"
)]
#![allow(
    clippy::missing_panics_doc,
    reason = "panicking constructs are forbidden by the workspace lints instead"
)]
#![allow(
    clippy::module_name_repetitions,
    reason = "names mirror the stock Python modules"
)]
#![allow(
    clippy::must_use_candidate,
    reason = "noise on pure getters; the results are values, not effects"
)]
#![allow(
    clippy::doc_markdown,
    reason = "docs quote stock Python identifiers verbatim"
)]

pub mod attrs;
pub mod exclude;
pub mod headers;
pub mod method;
pub mod metrics;
mod pattern;
pub mod pystr;
pub mod redact;
pub mod request;
pub mod response;
pub mod route;
pub mod semconv;
pub mod span_name;
pub mod status;
pub mod user_agent;

pub use attrs::{AttrValue, Attributes};
pub use exclude::{split_excluded_urls, Excluder};
pub use headers::{
    is_matchable, normalise_request_header_name, normalise_response_header_name, redact_value,
    NamePatterns,
};
pub use method::{capture_all_methods_from_env, sanitize_method};
pub use metrics::{
    active_requests_attributes, duration_attributes, filter, ACTIVE_REQUESTS_KEYS_NEW,
    ACTIVE_REQUESTS_KEYS_OLD, DURATION_KEYS_NEW, DURATION_KEYS_OLD,
};
pub use redact::{needs_python_redaction, redact_query_string};
pub use request::{
    collect_request_attributes, host_port_url, ClientAddr, HostPortUrl, RequestView, ServerAddr,
};
pub use response::{ends_server_span, MessageKind};
pub use route::{literal_prefix, Prefix, RouteIndex};
pub use semconv::{key, StabilityMode};
pub use span_name::{asgi_default_name, fastapi_route_name, starlette_route_name, RouteName};
pub use status::{
    int_from_python_str, server_status, HttpStatus, PythonInt, SpanStatusKind, StatusOutcome,
};
pub use user_agent::synthetic_type;
