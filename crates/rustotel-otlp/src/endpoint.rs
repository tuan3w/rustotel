// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Parsing of the plain-`http://` collector URL into what the HTTP client needs.
//!
//! Replaces the URL handling of `requests`/`urllib3` for the one request shape the exporter
//! sends. TLS is out of scope: `https://` and every other scheme are configuration errors.

use crate::config::{ConfigError, EndpointProblem};
use rustotel_core::resource::detectors::unquote;

/// A parsed plain-`http://` endpoint URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub(crate) host: String,
    pub(crate) port: u16,
    /// Request target: the path (default `/`) plus the query, with bytes that cannot appear in
    /// a request line percent-encoded.
    pub(crate) target: String,
    /// `Host` header value (port omitted when 80).
    pub(crate) host_header: String,
    /// `Authorization` header value derived from `user:password@` in the URL.
    pub(crate) authorization: Option<String>,
}

fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let packed =
            chunk.iter().fold(0u32, |acc, &b| acc << 8 | u32::from(b)) << (8 * (3 - chunk.len()));
        for symbol in 0..4 {
            if symbol <= chunk.len() {
                let sextet = (packed >> (18 - 6 * symbol)) & 63;
                out.push(char::from(ALPHABET[sextet as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Percent-encodes every byte of `tail` that is a control character, a space or non-ASCII.
fn encode_target(tail: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut target = String::with_capacity(tail.len() + 1);
    if !tail.starts_with('/') {
        target.push('/');
    }
    for byte in tail.bytes() {
        if byte <= 0x20 || byte >= 0x7f {
            target.push('%');
            target.push(char::from(HEX[usize::from(byte >> 4)]));
            target.push(char::from(HEX[usize::from(byte & 0x0f)]));
        } else {
            target.push(char::from(byte));
        }
    }
    target
}

/// Splits `host[:port]` or `[v6][:port]`; the port is returned unparsed.
pub(crate) fn split_host_port(
    hostport: &str,
    problem: impl Fn(EndpointProblem) -> ConfigError,
) -> Result<(&str, Option<&str>), ConfigError> {
    if let Some(bracketed) = hostport.strip_prefix('[') {
        let (host, after) = bracketed
            .split_once(']')
            .ok_or_else(|| problem(EndpointProblem::UnterminatedIpv6))?;
        return match after.strip_prefix(':') {
            Some(port) => Ok((host, Some(port))),
            None if after.is_empty() => Ok((host, None)),
            None => Err(problem(EndpointProblem::InvalidAuthority)),
        };
    }
    Ok(match hostport.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (hostport, None),
    })
}

impl Endpoint {
    /// Parses `http://[user:pass@]host[:port][/path][?query]`.
    ///
    /// # Errors
    ///
    /// A missing or non-`http` scheme, an empty or malformed host (control characters and spaces
    /// would break the `Host` header), a bad port.
    pub(crate) fn parse(url: &str) -> Result<Endpoint, ConfigError> {
        let invalid = |problem: EndpointProblem| ConfigError::InvalidEndpoint {
            url: url.to_owned(),
            problem,
        };
        let (scheme, rest) = url
            .split_once("://")
            .ok_or_else(|| invalid(EndpointProblem::MissingScheme))?;
        match scheme.to_ascii_lowercase().as_str() {
            "http" => {}
            "https" => return Err(invalid(EndpointProblem::Https)),
            other => {
                return Err(invalid(EndpointProblem::UnsupportedScheme(
                    other.to_owned(),
                )))
            }
        }
        let rest = rest.split('#').next().unwrap_or_default();
        let (authority, tail) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let (userinfo, hostport) = match authority.rsplit_once('@') {
            Some((userinfo, hostport)) => (Some(userinfo), hostport),
            None => (None, authority),
        };
        let (host, port) = split_host_port(hostport, invalid)?;
        if host.is_empty() {
            return Err(invalid(EndpointProblem::NoHost));
        }
        if host.bytes().any(|b| b <= 0x20 || b == 0x7f) {
            return Err(invalid(EndpointProblem::InvalidHost));
        }
        let port = match port {
            None | Some("") => 80,
            Some(p) => p
                .parse::<u16>()
                .map_err(|_| invalid(EndpointProblem::InvalidPort(p.to_owned())))?,
        };
        let bracketed_host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        let host_header = if port == 80 {
            bracketed_host
        } else {
            format!("{bracketed_host}:{port}")
        };
        let authorization = userinfo.map(|userinfo| {
            let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
            let credentials = format!("{}:{}", unquote(user), unquote(password));
            format!("Basic {}", base64(credentials.as_bytes()))
        });
        Ok(Endpoint {
            host: host.to_owned(),
            port,
            target: encode_target(tail),
            host_header,
            authorization,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), expected, "{input:?}");
        }
    }

    #[test]
    fn parses_authority_target_and_credentials() {
        let e = Endpoint::parse("http://u%40ser:p%3Aw@[::1]:4318/a b?q=1#frag").unwrap();
        assert_eq!(e.host, "::1");
        assert_eq!(e.port, 4318);
        assert_eq!(e.target, "/a%20b?q=1");
        assert_eq!(e.host_header, "[::1]:4318");
        assert_eq!(e.authorization.as_deref(), Some("Basic dUBzZXI6cDp3"));
        let e = Endpoint::parse("HTTP://collector").unwrap();
        assert_eq!(
            (e.port, e.target.as_str(), e.host_header.as_str()),
            (80, "/", "collector")
        );
    }

    #[test]
    fn rejects_hosts_that_would_inject_headers() {
        for url in [
            "http://a\r\nX-Injected: 1/",
            "http://a b/",
            "http://a\0b/",
            "http://[::1\r\n]/",
        ] {
            assert!(
                matches!(
                    Endpoint::parse(url),
                    Err(ConfigError::InvalidEndpoint {
                        problem: EndpointProblem::InvalidHost,
                        ..
                    })
                ),
                "{url:?}"
            );
        }
    }
}
