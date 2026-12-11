// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `OTEL_EXPORTER_OTLP_*` configuration of the gRPC exporter.
//!
//! Ports the constructors of `OTLPExporterMixin`
//! (`exporter/otlp/proto/grpc/exporter.py:287-409`) and the gRPC `OTLPSpanExporter`
//! (`trace_exporter/__init__.py:81-140`) of opentelemetry-python 1.45.3. The rules differ from
//! the HTTP exporter's: the endpoint is used as given (no `v1/traces`), a scheme-less
//! `host:port` is a TLS channel unless `OTEL_EXPORTER_OTLP_INSECURE=true`, and only `gzip` is
//! a compression.

use super::client::Target;
use super::status::{Code, CodeSet};
use crate::config::{
    parse_env_headers, parse_py_float, parse_timeout, Compression, ConfigError, UnsupportedFeature,
};
use crate::endpoint::split_host_port;
use std::time::Duration;

const DEFAULT_ENDPOINT: &str = "http://localhost:4317";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// The port gRPC's DNS resolver assumes for a target without one.
const DEFAULT_PORT: u16 = 443;
const RETRYABLE_CODES_VARIABLE: &str = "OTEL_PYTHON_EXPORTER_OTLP_GRPC_RETRYABLE_ERROR_CODES";

/// Everything [`OtlpGrpcExporter`](super::OtlpGrpcExporter) needs.
#[derive(Clone, Debug)]
pub struct GrpcConfig {
    /// The collector as an URL (`http://localhost:4317`; its path is ignored, like the stock
    /// exporter ignores it) or a bare `host:port` target.
    pub endpoint: String,
    /// `Some(true)` for a plaintext channel, `Some(false)` for TLS; `None` decides by the scheme:
    /// `http` is plaintext, anything else TLS. An `https` endpoint is TLS whatever this says.
    pub insecure: Option<bool>,
    /// Call metadata, sent as HTTP/2 headers. Names must be lower-case gRPC metadata keys.
    pub headers: Vec<(String, String)>,
    /// Deadline of one `export` call, retries included. Must be positive.
    pub timeout: Duration,
    /// `None` or `Gzip`: the only compressions the stock gRPC exporter has.
    pub compression: Compression,
    /// The status codes an export is retried on.
    pub retryable_codes: CodeSet,
}

impl Default for GrpcConfig {
    fn default() -> Self {
        GrpcConfig {
            endpoint: DEFAULT_ENDPOINT.to_owned(),
            insecure: None,
            headers: Vec::new(),
            timeout: DEFAULT_TIMEOUT,
            compression: Compression::None,
            retryable_codes: CodeSet::RETRYABLE,
        }
    }
}

/// `urlparse(endpoint)`: the lower-cased scheme, and the netloc when `//` follows.
fn scheme_and_netloc(endpoint: &str) -> (String, Option<&str>) {
    let (scheme, rest) = match endpoint.split_once(':') {
        Some((scheme, rest))
            if scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) =>
        {
            (scheme.to_ascii_lowercase(), rest)
        }
        _ => (String::new(), endpoint),
    };
    let netloc = rest
        .strip_prefix("//")
        .map(|after| &after[..after.find(['/', '?', '#']).unwrap_or(after.len())]);
    (scheme, netloc)
}

/// The compression of `OTEL_EXPORTER_OTLP_(TRACES_)COMPRESSION` (`environ_to_compression`).
fn compression_from_env(raw: &str) -> Result<Compression, ConfigError> {
    match raw.trim().to_lowercase().as_str() {
        "gzip" => Ok(Compression::Gzip),
        other => Err(ConfigError::InvalidCompression {
            value: other.to_owned(),
        }),
    }
}

/// `frozenset(StatusCode[code.strip().upper()] ...)` of the retryable-codes variable.
fn retryable_from_env(raw: &str) -> Result<CodeSet, ConfigError> {
    let mut set = CodeSet::of(&[]);
    for name in raw
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let code = Code::from_name(name).ok_or_else(|| ConfigError::InvalidStatusCode {
            name: name.to_owned(),
        })?;
        set = set.with(code);
    }
    Ok(set)
}

impl GrpcConfig {
    /// `OTEL_EXPORTER_OTLP_TRACES_*` then `OTEL_EXPORTER_OTLP_*`, with the stock gRPC exporter's
    /// precedence: a variable that is set but empty is skipped for the endpoint and headers
    /// (Python's `value or fallback`), and a zero traces timeout falls back to the general one.
    ///
    /// # Errors
    ///
    /// A malformed timeout, an unknown compression or status code, a variable that is not
    /// valid unicode. Endpoint and header problems surface in `GrpcConfig::validate`.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| match std::env::var(name) {
            Ok(value) => Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(ConfigError::NotUnicode {
                variable: name.to_owned(),
            }),
        })
    }

    /// [`GrpcConfig::from_env`] over an arbitrary variable lookup (no global state).
    ///
    /// # Errors
    ///
    /// As [`GrpcConfig::from_env`], plus whatever `lookup` returns.
    pub fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Result<Option<String>, ConfigError>,
    {
        let non_empty = |name: &str| Ok::<_, ConfigError>(lookup(name)?.filter(|v| !v.is_empty()));
        let endpoint = match non_empty("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")? {
            Some(endpoint) => endpoint,
            None => lookup("OTEL_EXPORTER_OTLP_ENDPOINT")?
                .unwrap_or_else(|| DEFAULT_ENDPOINT.to_owned()),
        };
        let headers = match non_empty("OTEL_EXPORTER_OTLP_TRACES_HEADERS")? {
            Some(raw) => raw,
            None => lookup("OTEL_EXPORTER_OTLP_HEADERS")?.unwrap_or_default(),
        };
        let insecure = match lookup("OTEL_EXPORTER_OTLP_TRACES_INSECURE")? {
            Some(value) => Some(value),
            None => lookup("OTEL_EXPORTER_OTLP_INSECURE")?,
        }
        .map(|value| value.to_lowercase() == "true");
        let traces_timeout = lookup("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT")?
            .filter(|raw| parse_py_float(raw) != Some(0.0));
        let timeout = match traces_timeout.or(lookup("OTEL_EXPORTER_OTLP_TIMEOUT")?) {
            Some(raw) => parse_timeout(&raw)?,
            None => DEFAULT_TIMEOUT,
        };
        let compression = match lookup("OTEL_EXPORTER_OTLP_TRACES_COMPRESSION")? {
            Some(raw) => compression_from_env(&raw)?,
            None => match lookup("OTEL_EXPORTER_OTLP_COMPRESSION")? {
                Some(raw) => compression_from_env(&raw)?,
                None => Compression::None,
            },
        };
        let retryable_codes = match lookup(RETRYABLE_CODES_VARIABLE)? {
            Some(raw) => retryable_from_env(&raw)?,
            None => CodeSet::RETRYABLE,
        };
        Ok(GrpcConfig {
            endpoint,
            insecure,
            headers: parse_env_headers(&headers, true),
            timeout,
            compression,
            retryable_codes,
        })
    }

    /// Resolves the endpoint and checks everything that would otherwise fail at the first
    /// call: a positive timeout, a compression the gRPC exporter has, metadata that gRPC
    /// accepts.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Unsupported`] when the stock exporter would use TLS or a target syntax
    /// this crate lacks (the stock exporter should be used instead), else the first invalid
    /// setting.
    pub(super) fn validate(&self) -> Result<Target, ConfigError> {
        let target = self.target()?;
        if self.timeout.is_zero() {
            return Err(ConfigError::InvalidTimeout {
                value: format!("{:?}", self.timeout),
                problem: crate::config::TimeoutProblem::NotPositive,
            });
        }
        if self.compression == Compression::Deflate {
            return Err(ConfigError::InvalidCompression {
                value: "deflate".to_owned(),
            });
        }
        for (name, value) in &self.headers {
            let key_ok = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'z' | b'_' | b'.' | b'-'));
            if !key_ok {
                return Err(ConfigError::InvalidHeaderName { name: name.clone() });
            }
            if !name.ends_with("-bin") && !value.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
                return Err(ConfigError::InvalidHeaderValue { name: name.clone() });
            }
        }
        Ok(target)
    }

    fn target(&self) -> Result<Target, ConfigError> {
        let endpoint = &self.endpoint;
        let unsupported = |feature| ConfigError::Unsupported {
            endpoint: endpoint.clone(),
            feature,
        };
        let (scheme, netloc) = scheme_and_netloc(endpoint);
        let insecure = scheme != "https" && self.insecure.unwrap_or(scheme == "http");
        if !insecure {
            return Err(unsupported(UnsupportedFeature::Tls));
        }
        let authority = netloc
            .filter(|netloc| !netloc.is_empty())
            .unwrap_or(endpoint);
        let syntax = || unsupported(UnsupportedFeature::TargetSyntax);
        let (host, port) = split_host_port(authority, |_| syntax())?;
        let port = match port {
            None => DEFAULT_PORT,
            Some(port) => port.parse().map_err(|_| syntax())?,
        };
        let bracketed = authority.starts_with('[');
        let bad_char =
            |b: u8| b <= 0x20 || b == 0x7f || b == b'/' || b == b'@' || (b == b':' && !bracketed);
        if host.is_empty() || host.bytes().any(bad_char) {
            return Err(syntax());
        }
        Ok(Target {
            host: host.to_owned(),
            port,
            authority: authority.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests;
