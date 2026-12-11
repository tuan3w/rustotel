// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `OTEL_EXPORTER_OTLP_*` configuration.
//!
//! Ports the endpoint, header, timeout and compression resolution of the OTLP/HTTP span
//! exporter of opentelemetry-python 1.45.3 (`_resolve_*` of
//! `exporter/otlp/proto/http/_common/__init__.py`, `OTLPSpanExporter.__init__` of
//! `trace_exporter/__init__.py`) and `parse_env_headers` (`opentelemetry/util/re.py`).
//! Deviations (no TLS, errors at configuration time instead of at the first POST):
//! `porting/otlp.md`.

use crate::endpoint::Endpoint;
use rustotel_core::diag;
use rustotel_core::resource::detectors::unquote;
use std::error::Error;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

const LOGGER: &str = "opentelemetry.exporter.otlp.proto.http.trace_exporter";
const LOGGER_COMMON: &str = "opentelemetry.exporter.otlp.proto.http._common";
const LOGGER_RE: &str = "opentelemetry.util.re";

const DEFAULT_ENDPOINT: &str = "http://localhost:4318";
const DEFAULT_TRACES_EXPORT_PATH: &str = "v1/traces";
/// `_DEFAULT_TIMEOUT` (seconds).
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// `_DEFAULT_MAX_REQUEST_SIZE`: 64 MiB.
const DEFAULT_MAX_REQUEST_SIZE: i64 = 64 * 1024 * 1024;

/// Why an endpoint URL was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EndpointProblem {
    /// No `scheme://` prefix (`requests` raises `MissingSchema`).
    MissingScheme,
    /// `https://`: TLS is not supported.
    Https,
    /// Any scheme other than `http`.
    UnsupportedScheme(String),
    /// `[` without the closing `]` of an IPv6 literal.
    UnterminatedIpv6,
    /// Garbage between the IPv6 literal and the port.
    InvalidAuthority,
    /// Empty host.
    NoHost,
    /// A control character or space in the host, which would corrupt the `Host` header.
    InvalidHost,
    /// A port that is not a `u16`.
    InvalidPort(String),
}

/// Why a timeout value was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TimeoutProblem {
    /// Not a Python `float()` literal.
    NotANumber,
    /// Zero, negative or non-finite: nothing can be waited on.
    NotPositive,
    /// Too large for a [`Duration`].
    OutOfRange,
}

/// An invalid exporter configuration, from the environment or from [`OtlpConfig`] fields.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigError {
    /// An environment variable holds bytes that are not UTF-8.
    NotUnicode {
        /// Variable name.
        variable: String,
    },
    /// The endpoint is not a usable plain-`http://` URL.
    InvalidEndpoint {
        /// The URL as configured.
        url: String,
        /// What is wrong with it.
        problem: EndpointProblem,
    },
    /// The timeout is not a positive number of seconds.
    InvalidTimeout {
        /// The value as configured.
        value: String,
        /// What is wrong with it.
        problem: TimeoutProblem,
    },
    /// The compression is none of `none`, `gzip`, `deflate`.
    InvalidCompression {
        /// The offending value, trimmed and lower-cased.
        value: String,
    },
    /// A header name that is not an HTTP token.
    InvalidHeaderName {
        /// The offending name.
        name: String,
    },
    /// A header value with a carriage return, line feed or NUL (request smuggling).
    InvalidHeaderValue {
        /// Name of the header whose value is invalid.
        name: String,
    },
    /// A name that is not a gRPC status code (`OTEL_PYTHON_EXPORTER_OTLP_GRPC_RETRYABLE_ERROR_CODES`).
    InvalidStatusCode {
        /// The offending name.
        name: String,
    },
    /// The stock gRPC exporter accepts the endpoint but this crate cannot honour it; the
    /// caller should use the stock exporter.
    Unsupported {
        /// The endpoint as configured.
        endpoint: String,
        /// What it needs.
        feature: UnsupportedFeature,
    },
}

/// What a gRPC endpoint needs that this crate does not provide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum UnsupportedFeature {
    /// A TLS channel: an `https://` endpoint, a bare `host:port` (the stock exporter secures
    /// it unless told otherwise) or `OTEL_EXPORTER_OTLP_INSECURE=false`.
    Tls,
    /// A gRPC target other than `host[:port]`, such as `unix:` or `dns:///`.
    TargetSyntax,
}

impl fmt::Display for UnsupportedFeature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            UnsupportedFeature::Tls => "TLS",
            UnsupportedFeature::TargetSyntax => "a gRPC target syntax other than host:port",
        })
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::NotUnicode { variable } => {
                write!(f, "environment variable {variable} is not valid unicode")
            }
            ConfigError::InvalidEndpoint { url, problem } => match problem {
                EndpointProblem::MissingScheme => write!(
                    f,
                    "Invalid URL '{url}': No scheme supplied. Perhaps you meant http://{url}?"
                ),
                EndpointProblem::Https => write!(
                    f,
                    "unsupported endpoint '{url}': https:// is not supported by rustotel (plain http:// only)"
                ),
                EndpointProblem::UnsupportedScheme(scheme) => {
                    write!(f, "unsupported endpoint '{url}': scheme '{scheme}' is not supported")
                }
                EndpointProblem::UnterminatedIpv6 => {
                    write!(f, "Invalid URL '{url}': unterminated IPv6 address")
                }
                EndpointProblem::InvalidAuthority => {
                    write!(f, "Invalid URL '{url}': invalid authority")
                }
                EndpointProblem::NoHost => write!(f, "Invalid URL '{url}': No host supplied"),
                EndpointProblem::InvalidHost => {
                    write!(f, "Invalid URL '{url}': invalid character in host")
                }
                EndpointProblem::InvalidPort(port) => {
                    write!(f, "Invalid URL '{url}': invalid port '{port}'")
                }
            },
            ConfigError::InvalidTimeout { value, problem } => match problem {
                TimeoutProblem::NotANumber => {
                    write!(f, "could not convert string to float: '{value}'")
                }
                TimeoutProblem::NotPositive => write!(
                    f,
                    "invalid OTLP timeout {value}: must be a positive finite number of seconds"
                ),
                TimeoutProblem::OutOfRange => {
                    write!(f, "invalid OTLP timeout {value}: out of range")
                }
            },
            ConfigError::InvalidCompression { value } => {
                write!(f, "'{value}' is not a valid Compression")
            }
            ConfigError::InvalidHeaderName { name } => write!(f, "Invalid header name '{name}'"),
            ConfigError::InvalidHeaderValue { name } => {
                write!(f, "Invalid return character or leading space in header: {name}")
            }
            ConfigError::InvalidStatusCode { name } => write!(f, "'{name}' is not a gRPC status code"),
            ConfigError::Unsupported { endpoint, feature } => write!(
                f,
                "the gRPC endpoint '{endpoint}' needs {feature}, which this exporter does not support"
            ),
        }
    }
}

impl Error for ConfigError {}

/// `Content-Encoding` of the request body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Compression {
    /// Uncompressed.
    #[default]
    None,
    /// RFC 1952 gzip member.
    Gzip,
    /// `Content-Encoding: deflate`, which is a zlib stream (RFC 1950), like Python's
    /// `zlib.compress`.
    Deflate,
}

impl Compression {
    /// The `Content-Encoding` header value, `None` when uncompressed.
    pub(crate) fn content_encoding(self) -> Option<&'static str> {
        match self {
            Compression::None => None,
            Compression::Gzip => Some("gzip"),
            Compression::Deflate => Some("deflate"),
        }
    }

    /// `Compression.from_str` of opentelemetry-exporter-otlp-common: `.strip().lower()`. The
    /// error is the normalised value.
    fn from_name(raw: &str) -> Result<Self, String> {
        match raw.trim().to_lowercase().as_str() {
            "none" => Ok(Compression::None),
            "gzip" => Ok(Compression::Gzip),
            "deflate" => Ok(Compression::Deflate),
            other => Err(other.to_owned()),
        }
    }
}

impl FromStr for Compression {
    type Err = ConfigError;

    fn from_str(raw: &str) -> Result<Self, ConfigError> {
        Compression::from_name(raw).map_err(|value| ConfigError::InvalidCompression { value })
    }
}

/// Everything [`OtlpHttpExporter`](crate::OtlpHttpExporter) needs.
#[derive(Clone, Debug)]
pub struct OtlpConfig {
    /// Full URL including the `/v1/traces` path (plain `http://` only).
    pub endpoint: String,
    /// Extra request headers, names lower-case (see [`OtlpConfig::merge_headers`]). They
    /// override the exporter's defaults case-insensitively; a `Content-Encoding` among them is
    /// sent instead of the one the compression implies.
    pub headers: Vec<(String, String)>,
    /// Deadline of one `export` call, retries included. Zero is accepted: every export then
    /// fails without a request, like `requests` refusing a zero timeout.
    pub timeout: Duration,
    /// Request body encoding.
    pub compression: Compression,
    /// Largest serialized request, measured before compression, that is sent; a larger batch
    /// is dropped. Zero or negative disables the limit.
    pub max_request_size: i64,
}

impl Default for OtlpConfig {
    fn default() -> Self {
        OtlpConfig {
            endpoint: append_trace_path(DEFAULT_ENDPOINT),
            headers: Vec::new(),
            timeout: DEFAULT_TIMEOUT,
            compression: Compression::None,
            max_request_size: DEFAULT_MAX_REQUEST_SIZE,
        }
    }
}

/// `f"{base_endpoint.removesuffix('/')}/{default_path}"` of `_resolve_endpoint`.
fn append_trace_path(base: &str) -> String {
    format!(
        "{}/{DEFAULT_TRACES_EXPORT_PATH}",
        base.strip_suffix('/').unwrap_or(base)
    )
}

/// `os.environ.get(name) or None`: a variable that is set but empty counts as unset.
fn non_empty<F>(lookup: &F, name: &str) -> Result<Option<String>, ConfigError>
where
    F: Fn(&str) -> Result<Option<String>, ConfigError>,
{
    Ok(lookup(name)?.filter(|value| !value.is_empty()))
}

/// `os.environ.get(OTEL_EXPORTER_OTLP_TRACES_<suffix>) or os.environ.get(OTEL_EXPORTER_OTLP_<suffix>)`.
fn traces_then_general<F>(lookup: &F, suffix: &str) -> Result<Option<String>, ConfigError>
where
    F: Fn(&str) -> Result<Option<String>, ConfigError>,
{
    match non_empty(lookup, &format!("OTEL_EXPORTER_OTLP_TRACES_{suffix}"))? {
        Some(value) => Ok(Some(value)),
        None => non_empty(lookup, &format!("OTEL_EXPORTER_OTLP_{suffix}")),
    }
}

/// Python's `repr(str)`.
fn py_str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c < ' ' || ('\u{7f}'..='\u{9f}').contains(&c) => {
                out.push_str(&format!("\\x{:02x}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `_resolve_timeout`: `float(raw)` seconds, an unparsable value is a warning and the default.
/// A negative value is a zero timeout (`max(deadline - time.time(), 0.0)`); a value `float`
/// accepts but nothing can wait on (`nan`, `inf`) is treated as unparsable.
fn resolve_timeout(raw: &str) -> Duration {
    match parse_py_float(raw).filter(|secs| secs.is_finite()) {
        Some(secs) => Duration::try_from_secs_f64(secs.max(0.0)).unwrap_or(Duration::MAX),
        None => {
            diag::warn(
                LOGGER_COMMON,
                &format!(
                    "Invalid timeout value {}, using default of {} seconds",
                    py_str_repr(raw),
                    DEFAULT_TIMEOUT.as_secs()
                ),
            );
            DEFAULT_TIMEOUT
        }
    }
}

/// `_resolve_compression`: an unsupported value is a warning and no compression.
fn resolve_compression(raw: &str) -> Compression {
    Compression::from_name(raw).unwrap_or_else(|value| {
        diag::warn(
            LOGGER_COMMON,
            &format!("Unsupported compression type: {value}"),
        );
        Compression::None
    })
}

fn is_header_token(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// CR, LF and NUL in a value would let a configured header smuggle further headers or a
/// request into the connection.
fn is_header_value_safe(value: &str) -> bool {
    !value.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0))
}

impl OtlpConfig {
    /// `OTEL_EXPORTER_OTLP_TRACES_*` then `OTEL_EXPORTER_OTLP_*`, defaults
    /// `http://localhost:4318/v1/traces`, 10 s, no compression, 64 MiB request limit. A
    /// variable that is set but empty counts as unset.
    ///
    /// * endpoint: `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` is used as is; otherwise
    ///   `OTEL_EXPORTER_OTLP_ENDPOINT` (default `http://localhost:4318`) without a trailing `/`
    ///   joined with `/v1/traces`.
    /// * headers: `..._TRACES_HEADERS` else `..._HEADERS`, parsed like `parse_env_headers` with
    ///   `liberal=True`; malformed entries are skipped with a warning.
    /// * timeout: `..._TRACES_TIMEOUT` else `..._TIMEOUT`, seconds (Python `float()`); an
    ///   invalid value is a warning and 10 s.
    /// * compression: `..._TRACES_COMPRESSION` else `..._COMPRESSION`: `none`, `gzip` or
    ///   `deflate`; an unsupported value is a warning and no compression.
    /// * `..._CERTIFICATE`, `..._CLIENT_CERTIFICATE`, `..._CLIENT_KEY`: ignored with a warning
    ///   (TLS is not supported).
    ///
    /// # Errors
    ///
    /// An unsupported or malformed endpoint (`https://` included), a variable that is not valid
    /// unicode, a header the exporter would refuse to send (see [`OtlpConfig::validate`]).
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| match std::env::var(name) {
            Ok(value) => Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(ConfigError::NotUnicode {
                variable: name.to_owned(),
            }),
        })
    }

    /// [`OtlpConfig::from_env`] over an arbitrary variable lookup (no global state).
    ///
    /// # Errors
    ///
    /// As [`OtlpConfig::from_env`], plus whatever `lookup` returns.
    pub fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Result<Option<String>, ConfigError>,
    {
        let endpoint = match non_empty(&lookup, "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")? {
            Some(endpoint) => endpoint,
            None => append_trace_path(
                &non_empty(&lookup, "OTEL_EXPORTER_OTLP_ENDPOINT")?
                    .unwrap_or_else(|| DEFAULT_ENDPOINT.to_owned()),
            ),
        };

        for suffix in ["CERTIFICATE", "CLIENT_KEY", "CLIENT_CERTIFICATE"] {
            if traces_then_general(&lookup, suffix)?.is_some() {
                diag::warn(
                    LOGGER,
                    &format!(
                        "OTEL_EXPORTER_OTLP_TRACES_{suffix}/OTEL_EXPORTER_OTLP_{suffix} is ignored: TLS is not supported by this exporter (only plain http:// endpoints)"
                    ),
                );
            }
        }

        let headers = parse_env_headers(
            &traces_then_general(&lookup, "HEADERS")?.unwrap_or_default(),
            true,
        );
        let timeout = traces_then_general(&lookup, "TIMEOUT")?
            .map_or(DEFAULT_TIMEOUT, |raw| resolve_timeout(&raw));
        let compression = resolve_compression(
            traces_then_general(&lookup, "COMPRESSION")?
                .as_deref()
                .unwrap_or("none"),
        );

        let config = OtlpConfig {
            endpoint,
            headers,
            timeout,
            compression,
            max_request_size: DEFAULT_MAX_REQUEST_SIZE,
        };
        config.validate()?;
        Ok(config)
    }

    /// `headers_.update({key.lower(): value})` of `_resolve_headers`: `headers` are merged over
    /// the ones already resolved, names lower-cased; a name that is already present keeps its
    /// position.
    pub fn merge_headers(&mut self, headers: impl IntoIterator<Item = (String, String)>) {
        for (name, value) in headers {
            let name = name.to_lowercase();
            match self.headers.iter_mut().find(|(n, _)| *n == name) {
                Some(slot) => slot.1 = value,
                None => self.headers.push((name, value)),
            }
        }
    }

    /// Checks everything that would otherwise fail at the first POST: the endpoint, header
    /// names (HTTP tokens) and header values (no CR, LF or NUL).
    ///
    /// # Errors
    ///
    /// The first problem found, as a [`ConfigError`].
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.parsed_endpoint().map(|_| ())
    }

    /// [`OtlpConfig::validate`] that also returns the parsed endpoint.
    pub(crate) fn parsed_endpoint(&self) -> Result<Endpoint, ConfigError> {
        let endpoint = Endpoint::parse(&self.endpoint)?;
        for (name, value) in &self.headers {
            if !is_header_token(name) {
                return Err(ConfigError::InvalidHeaderName { name: name.clone() });
            }
            if !is_header_value_safe(value) {
                return Err(ConfigError::InvalidHeaderValue { name: name.clone() });
            }
        }
        Ok(endpoint)
    }
}

/// Python `float(str)`: surrounding whitespace, optional sign, `inf`/`nan`, `_` between digits.
pub(crate) fn parse_py_float(s: &str) -> Option<f64> {
    let s = s.trim();
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let digit_at = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'_' && (i == 0 || !digit_at(i - 1) || !digit_at(i + 1)) {
            return None;
        }
    }
    s.replace('_', "").parse().ok()
}

/// `float(raw)` seconds for the gRPC exporter, which raises on an invalid value. Zero, negative
/// and non-finite values cannot be waited on, so they are rejected here, early.
pub(crate) fn parse_timeout(raw: &str) -> Result<Duration, ConfigError> {
    let invalid = |problem| ConfigError::InvalidTimeout {
        value: raw.to_owned(),
        problem,
    };
    let secs = parse_py_float(raw).ok_or_else(|| invalid(TimeoutProblem::NotANumber))?;
    if !secs.is_finite() || secs <= 0.0 {
        return Err(invalid(TimeoutProblem::NotPositive));
    }
    Duration::try_from_secs_f64(secs).map_err(|_| invalid(TimeoutProblem::OutOfRange))
}

// `opentelemetry.util.re`: hand-written matchers for its header regexes.

fn is_key_char(c: char) -> bool {
    matches!(c as u32,
        0x21 | 0x23..=0x27 | 0x2a | 0x2b | 0x2d | 0x2e | 0x30..=0x39 | 0x41..=0x5a | 0x5e..=0x7a | 0x7c | 0x7e)
}

fn is_value_char(c: char, liberal: bool) -> bool {
    matches!(c as u32, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e)
        || (liberal && c == ' ')
}

fn is_ows(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// `fullmatch` of `OWS KEY OWS = OWS VALUE OWS` (`header` is already stripped). Returns the
/// text before and after the first `=` (the regex `match_string.split("=", 1)`).
fn match_header(header: &str, liberal: bool) -> Option<(&str, &str)> {
    let after_ows = header.trim_start_matches(is_ows);
    let key_len = after_ows
        .find(|c: char| !is_key_char(c))
        .unwrap_or(after_ows.len());
    if key_len == 0 {
        return None;
    }
    let (_key, after_key) = after_ows.split_at(key_len);
    let value = after_key
        .trim_start_matches(is_ows)
        .strip_prefix('=')?
        .trim_matches(is_ows);
    if !value.chars().all(|c| is_value_char(c, liberal)) {
        return None;
    }
    // Neither the key characters nor the whitespace include `=`: the first `=` is the separator.
    header.split_once('=')
}

/// Port of `parse_env_headers(s, liberal)`: later duplicates overwrite the value of the first
/// occurrence (a Python `dict`), names are lower-cased. Malformed entries are skipped with a
/// warning.
pub(crate) fn parse_env_headers(s: &str, liberal: bool) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut insert =
        |name: String, value: String| match headers.iter_mut().find(|(n, _)| *n == name) {
            Some(slot) => slot.1 = value,
            None => headers.push((name, value)),
        };
    let mut pieces = s.split(',').enumerate().peekable();
    while let Some((i, piece)) = pieces.next() {
        // `re.split(r"[ \t]*,[ \t]*", s)`: whitespace adjacent to a comma belongs to the comma.
        let mut header = piece;
        if i != 0 {
            header = header.trim_start_matches(is_ows);
        }
        if pieces.peek().is_some() {
            header = header.trim_end_matches(is_ows);
        }
        if header.is_empty() {
            continue;
        }
        let stripped = header.trim();
        if let Some((name, value)) = match_header(stripped, false) {
            insert(
                unquote(name).trim().to_lowercase(),
                unquote(value).trim().to_owned(),
            );
        } else if !liberal {
            diag::warn(
                LOGGER_RE,
                &format!(
                    "Header format invalid! Header values in environment variables must be URL encoded per the OpenTelemetry Protocol Exporter specification: {header}"
                ),
            );
        } else if let Some((name, value)) = match_header(stripped, true) {
            insert(name.trim().to_lowercase(), value.trim().to_owned());
        } else {
            diag::warn(
                LOGGER_RE,
                &format!(
                    "Header format invalid! Header values in environment variables must be URL encoded per the OpenTelemetry Protocol Exporter specification or a comma separated list of name=value occurrences: {header}"
                ),
            );
        }
    }
    headers
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustotel_core::diag::Level;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::Once;

    thread_local! {
        static LOGS: RefCell<Vec<(Level, String, String)>> = const { RefCell::new(Vec::new()) };
    }

    /// The diag handler runs on the calling thread, so a thread-local sink gives every test
    /// its own log (tests run on separate threads).
    fn capture() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            rustotel_core::diag::set_handler(Box::new(|level, logger, message| {
                LOGS.with(|l| {
                    l.borrow_mut()
                        .push((level, logger.to_owned(), message.to_owned()))
                });
            }));
        });
        LOGS.with(|l| l.borrow_mut().clear());
    }

    fn logged() -> Vec<(Level, String, String)> {
        LOGS.with(|l| l.borrow().clone())
    }

    fn env(vars: &[(&str, &str)]) -> Result<OtlpConfig, ConfigError> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        OtlpConfig::from_lookup(|name| Ok(map.get(name).cloned()))
    }

    const OS_ENV_HEADERS: &str = "envHeader1=val1,envHeader2=val2,User-agent=Overridden";

    fn h(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn test_resolve_endpoint() {
        // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_common.py::TestResolveCommon::test_resolve_endpoint
        // (the metrics and logs paths do not exist here)
        let cases: [(&str, Vars, &str); 6] = [
            (
                "per_signal_verbatim",
                &[
                    (
                        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
                        "http://per-signal:4318/v1/traces",
                    ),
                    ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://base:4318"),
                ],
                "http://per-signal:4318/v1/traces",
            ),
            (
                "base_no_trailing_slash",
                &[("OTEL_EXPORTER_OTLP_ENDPOINT", "http://base:4318")],
                "http://base:4318/v1/traces",
            ),
            (
                "base_trailing_slash_normalized",
                &[("OTEL_EXPORTER_OTLP_ENDPOINT", "http://base:4318/")],
                "http://base:4318/v1/traces",
            ),
            (
                "empty_per_signal_falls_back",
                &[
                    ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://base:4318"),
                    ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", ""),
                ],
                "http://base:4318/v1/traces",
            ),
            (
                "empty_base_falls_back_to_default",
                &[("OTEL_EXPORTER_OTLP_ENDPOINT", "")],
                "http://localhost:4318/v1/traces",
            ),
            ("default_traces", &[], "http://localhost:4318/v1/traces"),
        ];
        for (label, vars, expected) in cases {
            assert_eq!(env(vars).unwrap().endpoint, expected, "{label}");
        }
    }

    type Vars<'a> = &'a [(&'a str, &'a str)];

    type HeaderCase<'a> = (
        &'a str,
        &'a [(&'a str, &'a str)],
        &'a [(&'a str, &'a str)],
        &'a [(&'a str, &'a str)],
    );

    #[test]
    fn test_resolve_headers() {
        // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_common.py::TestResolveCommon::test_resolve_headers
        // (the default headers are added when the request is built: `exporter::headers`)
        let cases: [HeaderCase; 5] = [
            ("defaults_only", &[], &[], &[]),
            (
                "general_env_merged",
                &[("OTEL_EXPORTER_OTLP_HEADERS", "k1=v1,k2=v2")],
                &[],
                &[("k1", "v1"), ("k2", "v2")],
            ),
            // the per-signal variable is used instead of (not merged with) the general one
            (
                "per_signal_overrides_general",
                &[
                    ("OTEL_EXPORTER_OTLP_HEADERS", "api-key=general,shared=g"),
                    ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", "api-key=per-signal"),
                ],
                &[],
                &[("api-key", "per-signal")],
            ),
            // an empty per-signal variable falls back to the general one
            (
                "empty_per_signal_falls_back_to_general",
                &[
                    ("OTEL_EXPORTER_OTLP_HEADERS", "api-key=general"),
                    ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", ""),
                ],
                &[],
                &[("api-key", "general")],
            ),
            // an explicit argument wins over the environment, case-insensitively
            (
                "explicit_arg_overrides",
                &[("OTEL_EXPORTER_OTLP_HEADERS", "api-key=from-env")],
                &[("api-key", "explicit"), ("Content-Type", "text/plain")],
                &[("api-key", "explicit"), ("content-type", "text/plain")],
            ),
        ];
        for (label, vars, explicit, expected) in cases {
            let mut cfg = env(vars).unwrap();
            cfg.merge_headers(
                explicit
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
            );
            assert_eq!(cfg.headers, h(expected), "{label}");
        }
    }

    #[test]
    fn test_resolve_timeout() {
        // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_common.py::TestResolveCommon::test_resolve_timeout
        let cases: [(&str, Vars, Duration, bool); 7] = [
            (
                "per_signal_wins",
                &[
                    ("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", "5"),
                    ("OTEL_EXPORTER_OTLP_TIMEOUT", "7"),
                ],
                Duration::from_secs(5),
                false,
            ),
            (
                "falls_back_to_general",
                &[("OTEL_EXPORTER_OTLP_TIMEOUT", "7")],
                Duration::from_secs(7),
                false,
            ),
            (
                "fractional",
                &[("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", "2.5")],
                Duration::from_millis(2500),
                false,
            ),
            ("default", &[], DEFAULT_TIMEOUT, false),
            (
                "empty_per_signal_falls_back_to_general",
                &[
                    ("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", ""),
                    ("OTEL_EXPORTER_OTLP_TIMEOUT", "7"),
                ],
                Duration::from_secs(7),
                false,
            ),
            (
                "empty_falls_back_to_default",
                &[("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", "")],
                DEFAULT_TIMEOUT,
                false,
            ),
            (
                "invalid_value_logs_and_defaults",
                &[("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", "not-a-number")],
                DEFAULT_TIMEOUT,
                true,
            ),
        ];
        for (label, vars, expected, warns) in cases {
            capture();
            assert_eq!(env(vars).unwrap().timeout, expected, "{label}");
            let logs = logged();
            assert_eq!(!logs.is_empty(), warns, "{label}: {logs:?}");
            if warns {
                assert_eq!(logs[0].0, Level::Warning);
                assert_eq!(logs[0].1, "opentelemetry.exporter.otlp.proto.http._common");
                assert_eq!(
                    logs[0].2,
                    "Invalid timeout value 'not-a-number', using default of 10 seconds"
                );
            }
        }
    }

    #[test]
    fn test_resolve_compression() {
        // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_common.py::TestResolveCommon::test_resolve_compression
        let cases: [(&str, Vars, Compression, bool); 9] = [
            (
                "gzip",
                &[("OTEL_EXPORTER_OTLP_TRACES_COMPRESSION", "gzip")],
                Compression::Gzip,
                false,
            ),
            (
                "deflate",
                &[("OTEL_EXPORTER_OTLP_TRACES_COMPRESSION", "deflate")],
                Compression::Deflate,
                false,
            ),
            (
                "none",
                &[("OTEL_EXPORTER_OTLP_TRACES_COMPRESSION", "none")],
                Compression::None,
                false,
            ),
            (
                "case_and_whitespace",
                &[("OTEL_EXPORTER_OTLP_TRACES_COMPRESSION", "  GzIp  ")],
                Compression::Gzip,
                false,
            ),
            (
                "falls_back_to_general",
                &[("OTEL_EXPORTER_OTLP_COMPRESSION", "deflate")],
                Compression::Deflate,
                false,
            ),
            (
                "per_signal_wins",
                &[
                    ("OTEL_EXPORTER_OTLP_TRACES_COMPRESSION", "gzip"),
                    ("OTEL_EXPORTER_OTLP_COMPRESSION", "deflate"),
                ],
                Compression::Gzip,
                false,
            ),
            (
                "empty_per_signal_falls_back_to_general",
                &[
                    ("OTEL_EXPORTER_OTLP_TRACES_COMPRESSION", ""),
                    ("OTEL_EXPORTER_OTLP_COMPRESSION", "gzip"),
                ],
                Compression::Gzip,
                false,
            ),
            ("default", &[], Compression::None, false),
            (
                "invalid_warns",
                &[("OTEL_EXPORTER_OTLP_TRACES_COMPRESSION", "bogus")],
                Compression::None,
                true,
            ),
        ];
        for (label, vars, expected, warns) in cases {
            capture();
            assert_eq!(env(vars).unwrap().compression, expected, "{label}");
            let logs = logged();
            assert_eq!(!logs.is_empty(), warns, "{label}: {logs:?}");
            if warns {
                assert_eq!(logs[0].0, Level::Warning);
                assert_eq!(logs[0].1, "opentelemetry.exporter.otlp.proto.http._common");
                assert_eq!(logs[0].2, "Unsupported compression type: bogus");
            }
        }
    }

    #[test]
    fn test_configuration_precedence() {
        // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_configuration_precedence
        // (the constructor arguments are the fields the bindings assign; the default headers
        // and the Content-Encoding header are built with the request: `exporter::headers`)
        let common_env = [
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://common.example:4318"),
            ("OTEL_EXPORTER_OTLP_HEADERS", "common-key=common-value"),
            ("OTEL_EXPORTER_OTLP_COMPRESSION", "gzip"),
            ("OTEL_EXPORTER_OTLP_TIMEOUT", "5"),
        ];
        let signal_env = [
            (
                "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
                "http://signal.example:4318/v1/traces",
            ),
            (
                "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
                "signal-key=signal-value",
            ),
            ("OTEL_EXPORTER_OTLP_TRACES_COMPRESSION", "deflate"),
            ("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", "7"),
        ];
        let both: Vec<_> = common_env.iter().chain(&signal_env).copied().collect();

        let defaults = env(&[]).unwrap();
        assert_eq!(defaults.endpoint, "http://localhost:4318/v1/traces");
        assert_eq!(defaults.compression, Compression::None);
        assert!(defaults.headers.is_empty());
        assert_eq!(defaults.timeout, Duration::from_secs(10));
        assert_eq!(defaults.max_request_size, 64 * 1024 * 1024);

        let common = env(&common_env).unwrap();
        assert_eq!(common.endpoint, "http://common.example:4318/v1/traces");
        assert_eq!(common.compression, Compression::Gzip);
        assert_eq!(common.headers, h(&[("common-key", "common-value")]));
        assert_eq!(common.timeout, Duration::from_secs(5));

        let signal = env(&both).unwrap();
        assert_eq!(signal.endpoint, "http://signal.example:4318/v1/traces");
        assert_eq!(signal.compression, Compression::Deflate);
        assert_eq!(signal.headers, h(&[("signal-key", "signal-value")]));
        assert_eq!(signal.timeout, Duration::from_secs(7));

        let mut explicit = env(&both).unwrap();
        explicit.endpoint = "http://explicit.example:4318/v1/traces".to_owned();
        explicit.merge_headers([("explicit-key".to_owned(), "explicit-value".to_owned())]);
        explicit.compression = Compression::None;
        explicit.timeout = Duration::from_secs(9);
        assert_eq!(
            explicit.headers,
            h(&[
                ("signal-key", "signal-value"),
                ("explicit-key", "explicit-value")
            ])
        );
        assert_eq!(explicit.validate(), Ok(()));
    }

    #[test]
    fn certificates_are_ignored_with_a_warning() {
        capture();
        let cfg = env(&[
            ("OTEL_EXPORTER_OTLP_CERTIFICATE", "os/env/base.crt"),
            (
                "OTEL_EXPORTER_OTLP_CLIENT_CERTIFICATE",
                "os/env/client-cert.pem",
            ),
            ("OTEL_EXPORTER_OTLP_CLIENT_KEY", ""),
            (
                "OTEL_EXPORTER_OTLP_TRACES_CLIENT_KEY",
                "traces/client-key.pem",
            ),
        ])
        .unwrap();
        assert_eq!(cfg.endpoint, "http://localhost:4318/v1/traces");
        let warned: Vec<_> = logged()
            .into_iter()
            .filter(|l| l.2.contains("TLS is not supported"))
            .collect();
        assert_eq!(warned.len(), 3, "{warned:?}");
        assert!(warned.iter().all(|l| l.0 == Level::Warning
            && l.1 == "opentelemetry.exporter.otlp.proto.http.trace_exporter"));
        capture();
        env(&[("OTEL_EXPORTER_OTLP_CERTIFICATE", "")]).unwrap();
        assert!(logged().is_empty());
    }

    #[test]
    fn https_and_schemeless_endpoints_are_errors() {
        let https = [(
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "https://traces.endpoint.env",
        )];
        assert!(env(&https).unwrap_err().to_string().contains("https://"));
        assert!(env(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "localhost:4318")]).is_err());
    }

    #[test]
    fn traces_endpoint_is_used_as_is() {
        let cfg = env(&[
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://general:4318"),
            (
                "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
                "http://traces:9999/custom",
            ),
        ])
        .unwrap();
        assert_eq!(cfg.endpoint, "http://traces:9999/custom");
    }

    #[test]
    fn malformed_env_headers_are_a_warning() {
        capture();
        let cfg = env(&[(
            "OTEL_EXPORTER_OTLP_HEADERS",
            "envHeader1=val1,envHeader2=val2,missingValue",
        )])
        .unwrap();
        assert_eq!(
            cfg.headers,
            h(&[("envheader1", "val1"), ("envheader2", "val2")])
        );
        let logs = logged();
        assert_eq!(
            logs[0].2,
            "Header format invalid! Header values in environment variables must be URL encoded per the OpenTelemetry Protocol Exporter specification or a comma separated list of name=value occurrences: missingValue"
        );
        assert_eq!(logs[0].0, Level::Warning);
        assert_eq!(
            env(&[("OTEL_EXPORTER_OTLP_HEADERS", OS_ENV_HEADERS)])
                .unwrap()
                .headers,
            h(&[
                ("envheader1", "val1"),
                ("envheader2", "val2"),
                ("user-agent", "Overridden")
            ])
        );
    }

    #[test]
    fn timeouts_follow_python_float() {
        capture();
        let timeout = |raw: &str| env(&[("OTEL_EXPORTER_OTLP_TIMEOUT", raw)]).unwrap().timeout;
        assert_eq!(timeout(" 1.5 "), Duration::from_millis(1500));
        assert_eq!(timeout("1_0"), Duration::from_secs(10));
        assert_eq!(timeout("1e1"), Duration::from_secs(10));
        // zero is respected; a negative timeout is a zero one
        assert_eq!(timeout("0"), Duration::ZERO);
        assert_eq!(timeout("-3"), Duration::ZERO);
        assert_eq!(timeout("1e30"), Duration::MAX);
        assert!(logged().is_empty());
        for raw in ["nan", "inf", "-inf", "1__0", "_1", "5s"] {
            capture();
            assert_eq!(timeout(raw), DEFAULT_TIMEOUT, "{raw:?}");
            assert_eq!(
                logged()[0].2,
                format!(
                    "Invalid timeout value {}, using default of 10 seconds",
                    py_str_repr(raw)
                )
            );
        }
    }

    #[test]
    fn python_str_repr_quotes_like_repr() {
        for (raw, repr) in [
            ("abc", "'abc'"),
            ("it's", "\"it's\""),
            ("a'b\"c", "'a\\'b\"c'"),
            ("a\\b", "'a\\\\b'"),
            ("tab\there\n", "'tab\\there\\n'"),
            ("\u{1}\u{7f}\u{85}", "'\\x01\\x7f\\x85'"),
            ("é€", "'é€'"),
            ("", "''"),
        ] {
            assert_eq!(py_str_repr(raw), repr, "{raw:?}");
        }
    }

    #[test]
    fn merge_headers_keeps_positions_and_lowercases_names() {
        let mut cfg = OtlpConfig {
            headers: h(&[("a", "1"), ("b", "2")]),
            ..OtlpConfig::default()
        };
        cfg.merge_headers([
            ("B".to_owned(), "3".to_owned()),
            ("C".to_owned(), "4".to_owned()),
        ]);
        assert_eq!(cfg.headers, h(&[("a", "1"), ("b", "3"), ("c", "4")]));
    }

    #[test]
    fn a_zero_timeout_validates() {
        let cfg = OtlpConfig {
            timeout: Duration::ZERO,
            ..OtlpConfig::default()
        };
        assert_eq!(cfg.validate(), Ok(()));
    }

    // Cases ported from opentelemetry-api/tests/util/test_re.py.

    type Case = (&'static str, Vec<(&'static str, &'static str)>, bool);

    fn common_cases() -> Vec<Case> {
        vec![
            // invalid header name
            ("=value", vec![], true),
            ("}key=value", vec![], true),
            ("@key()=value", vec![], true),
            ("/key=value", vec![], true),
            // invalid header value
            ("name=\\", vec![], true),
            ("name=value\"", vec![], true),
            ("name=;value", vec![], true),
            // different header values
            ("name=", vec![("name", "")], false),
            ("name===value=", vec![("name", "==value=")], false),
            // url-encoded headers
            (
                "key=value%20with%20space",
                vec![("key", "value with space")],
                false,
            ),
            ("key%21=value", vec![("key!", "value")], false),
            ("%20key%20=%20value%20", vec![("key", "value")], false),
            // header name case normalization
            ("Key=Value", vec![("key", "Value")], false),
            // mix of valid and invalid headers
            (
                "name1=value1,invalidName, name2 =   value2   , name3=value3==",
                vec![
                    ("name1", "value1"),
                    ("name2", "value2"),
                    ("name3", "value3=="),
                ],
                true,
            ),
            (
                "=name=valu3; key1; key2, content  =  application, red=\tvelvet; cake",
                vec![("content", "application")],
                true,
            ),
        ]
    }

    #[test]
    fn test_parse_env_headers() {
        // ported from test_re.py::TestParseHeaders::test_parse_env_headers
        capture();
        let mut cases = common_cases();
        cases.push(("key=value othervalue", vec![], true));
        for (input, expected, warn) in cases {
            LOGS.with(|l| l.borrow_mut().clear());
            assert_eq!(parse_env_headers(input, false), h(&expected), "{input:?}");
            let logs = logged();
            assert_eq!(!logs.is_empty(), warn, "{input:?}: {logs:?}");
            if warn {
                assert!(
                    logs[0].2.contains(
                        "Header format invalid! Header values in environment variables must be URL encoded per the OpenTelemetry Protocol Exporter specification:"
                    ),
                    "{input:?}: {}",
                    logs[0].2
                );
                assert_eq!(logs[0].1, "opentelemetry.util.re");
            }
        }
    }

    #[test]
    fn test_parse_env_headers_liberal() {
        // ported from test_re.py::TestParseHeaders::test_parse_env_headers_liberal
        capture();
        let mut cases = common_cases();
        cases.push((
            "key=value othervalue",
            vec![("key", "value othervalue")],
            false,
        ));
        cases.push((
            "key=value Other_Value==",
            vec![("key", "value Other_Value==")],
            false,
        ));
        for (input, expected, warn) in cases {
            LOGS.with(|l| l.borrow_mut().clear());
            assert_eq!(parse_env_headers(input, true), h(&expected), "{input:?}");
            let logs = logged();
            assert_eq!(!logs.is_empty(), warn, "{input:?}: {logs:?}");
            if warn {
                assert!(
                    logs[0].2.contains(
                        "Header format invalid! Header values in environment variables must be URL encoded per the OpenTelemetry Protocol Exporter specification or a comma separated list of name=value occurrences:"
                    ),
                    "{input:?}: {}",
                    logs[0].2
                );
            }
        }
    }

    #[test]
    fn duplicate_header_overwrites_value_and_keeps_first_position() {
        assert_eq!(
            parse_env_headers("a=1,b=2,A=3", false),
            h(&[("a", "3"), ("b", "2")])
        );
    }

    #[test]
    fn header_injection_is_rejected_at_config_time() {
        let mut cfg = OtlpConfig {
            headers: h(&[("x-ok", "fine")]),
            ..OtlpConfig::default()
        };
        assert_eq!(cfg.validate(), Ok(()));
        for (name, value) in [
            ("x\r\nevil", "v"),
            ("", "v"),
            ("a b", "v"),
            ("x", "a\r\nInjected: 1"),
            ("x", "a\nb"),
            ("x", "nul\0"),
        ] {
            cfg.headers = h(&[(name, value)]);
            assert!(
                matches!(
                    cfg.validate(),
                    Err(ConfigError::InvalidHeaderName { .. }
                        | ConfigError::InvalidHeaderValue { .. })
                ),
                "{name:?}: {value:?}"
            );
        }
        // a percent-encoded CRLF in the environment decodes into a value that must not be sent
        assert_eq!(
            env(&[("OTEL_EXPORTER_OTLP_HEADERS", "a=b%0D%0Ax-evil:1")]).unwrap_err(),
            ConfigError::InvalidHeaderValue {
                name: "a".to_owned()
            }
        );
    }
}
