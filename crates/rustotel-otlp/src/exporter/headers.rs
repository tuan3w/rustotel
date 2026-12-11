// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The request header block: `_resolve_headers` (`_common/__init__.py`) and the
//! `Content-Encoding` of `_OTLPHTTPClient` (`opentelemetry-exporter-otlp-common`), merged over
//! the default headers of a `requests.Session`.

use crate::config::OtlpConfig;
use crate::endpoint::Endpoint;

/// Value of the `User-Agent` header (Python sends `OTel-OTLP-Exporter-Python/<version>`).
pub const USER_AGENT: &str = concat!("rustotel/", env!("CARGO_PKG_VERSION"));

/// Headers in insertion order; names compare case-insensitively like `requests`'
/// `CaseInsensitiveDict`: setting an existing name keeps its position and takes the new
/// spelling and value.
#[derive(Default)]
struct Headers(Vec<(String, String)>);

impl Headers {
    fn contains(&self, name: &str) -> bool {
        self.0.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))
    }

    fn set(&mut self, name: &str, value: &str) {
        match self
            .0
            .iter_mut()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
        {
            Some(slot) => *slot = (name.to_owned(), value.to_owned()),
            None => self.0.push((name.to_owned(), value.to_owned())),
        }
    }
}

fn push_header(block: &mut Vec<u8>, name: &str, value: &str) {
    block.extend_from_slice(name.as_bytes());
    block.extend_from_slice(b": ");
    block.extend_from_slice(value.as_bytes());
    block.extend_from_slice(b"\r\n");
}

/// The header lines written after the request line, without `Content-Length`.
///
/// The exporter's own headers are `content-type`, `user-agent` (`_OTLP_HTTP_HEADERS`), the
/// configured ones over them and a `Content-Encoding` for the compression unless the
/// configuration has one. They are merged over the defaults of the `requests` session
/// (`User-Agent`, `Accept-Encoding`, `Accept`, `Connection: keep-alive`), which keep their
/// position; `Authorization` from the URL comes last and yields to the configured one. `Host`
/// and `Content-Length` are never taken from the configuration.
///
/// The headers in `config` must have passed [`OtlpConfig::validate`].
pub(super) fn header_block(config: &OtlpConfig, endpoint: &Endpoint) -> Vec<u8> {
    let mut request = Headers::default();
    request.set("content-type", "application/x-protobuf");
    request.set("user-agent", USER_AGENT);
    for (name, value) in &config.headers {
        request.set(name, value);
    }
    if let Some(encoding) = config.compression.content_encoding() {
        if !request.contains("content-encoding") {
            request.set("Content-Encoding", encoding);
        }
    }

    let mut headers = Headers::default();
    for (name, value) in [
        ("User-Agent", USER_AGENT),
        ("Accept-Encoding", "gzip, deflate"),
        ("Accept", "*/*"),
        ("Connection", "keep-alive"),
    ] {
        headers.set(name, value);
    }
    for (name, value) in &request.0 {
        headers.set(name, value);
    }

    let mut block = Vec::new();
    push_header(&mut block, "Host", &endpoint.host_header);
    for (name, value) in &headers.0 {
        if !name.eq_ignore_ascii_case("host") && !name.eq_ignore_ascii_case("content-length") {
            push_header(&mut block, name, value);
        }
    }
    if let (Some(authorization), false) =
        (&endpoint.authorization, headers.contains("Authorization"))
    {
        push_header(&mut block, "Authorization", authorization);
    }
    block
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Compression;
    use std::time::Duration;

    fn block(headers: &[(&str, &str)], compression: Compression, url: &str) -> String {
        let config = OtlpConfig {
            endpoint: url.to_owned(),
            headers: headers
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect(),
            timeout: Duration::from_secs(1),
            compression,
            max_request_size: 0,
        };
        let endpoint = Endpoint::parse(url).unwrap();
        String::from_utf8(header_block(&config, &endpoint)).unwrap()
    }

    #[test]
    fn defaults_in_requests_order() {
        let ua = USER_AGENT;
        assert_eq!(
            block(&[], Compression::Gzip, "http://h:1/p"),
            format!(
                "Host: h:1\r\nuser-agent: {ua}\r\nAccept-Encoding: gzip, deflate\r\nAccept: */*\r\nConnection: keep-alive\r\ncontent-type: application/x-protobuf\r\nContent-Encoding: gzip\r\n"
            )
        );
    }

    #[test]
    fn configured_headers_win_except_host_and_content_length() {
        let ua = USER_AGENT;
        let got = block(
            &[
                ("x-key", "1"),
                ("content-TYPE", "text/plain"),
                ("Host", "evil"),
                ("content-length", "7"),
                ("connection", "close"),
            ],
            Compression::Deflate,
            "http://user:pw@h/p",
        );
        assert_eq!(
            got,
            format!(
                "Host: h\r\nuser-agent: {ua}\r\nAccept-Encoding: gzip, deflate\r\nAccept: */*\r\nconnection: close\r\ncontent-TYPE: text/plain\r\nx-key: 1\r\nContent-Encoding: deflate\r\nAuthorization: Basic dXNlcjpwdw==\r\n"
            )
        );
    }

    #[test]
    fn a_configured_content_encoding_is_not_replaced() {
        // `any(key.lower() == "content-encoding" ...)`: the compression only adds the header
        // when it is absent
        let ua = USER_AGENT;
        assert_eq!(
            block(&[("Content-Encoding", "br")], Compression::Gzip, "http://h/p"),
            format!(
                "Host: h\r\nuser-agent: {ua}\r\nAccept-Encoding: gzip, deflate\r\nAccept: */*\r\nConnection: keep-alive\r\ncontent-type: application/x-protobuf\r\nContent-Encoding: br\r\n"
            )
        );
        let uncompressed = block(
            &[("content-encoding", "br")],
            Compression::None,
            "http://h/p",
        );
        assert!(
            uncompressed.ends_with("content-encoding: br\r\n"),
            "{uncompressed}"
        );
    }

    #[test]
    fn a_configured_authorization_beats_the_one_from_the_url() {
        let got = block(
            &[("authorization", "Bearer t")],
            Compression::None,
            "http://u:p@h/p",
        );
        assert!(got.contains("authorization: Bearer t\r\n"), "{got}");
        assert_eq!(got.matches("uthorization").count(), 1, "{got}");
    }
}
