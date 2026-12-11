// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Semantic-convention stability modes and the attribute keys the ASGI instrumentation emits.

use crate::pystr;

/// The HTTP semantic-convention opt-in mode (`OTEL_SEMCONV_STABILITY_OPT_IN`), the HTTP half of
/// stock `_StabilityMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StabilityMode {
    /// Old attribute names only (`_StabilityMode.DEFAULT`).
    #[default]
    Default,
    /// New attribute names only (`http`).
    Http,
    /// Both generations (`http/dup`).
    HttpDup,
}

impl StabilityMode {
    /// Stock `_report_old`: everything except the new-only mode.
    pub fn report_old(self) -> bool {
        self != Self::Http
    }

    /// Stock `_report_new`: everything except the old-only mode.
    pub fn report_new(self) -> bool {
        self != Self::Default
    }

    /// The HTTP signal of stock `_OpenTelemetrySemanticConventionStability._initialize`.
    ///
    /// `value` is the raw `OTEL_SEMCONV_STABILITY_OPT_IN` text: comma separated, each entry
    /// stripped. `http/dup` wins over `http` wherever it appears; an unset or empty value, or one
    /// naming neither, is [`StabilityMode::Default`]. Entries for other signals are ignored.
    pub fn from_opt_in(value: Option<&str>) -> Self {
        let mut http = false;
        for entry in value.unwrap_or_default().split(',').map(pystr::strip) {
            match entry {
                "http/dup" => return Self::HttpDup,
                "http" => http = true,
                _ => {}
            }
        }
        if http {
            Self::Http
        } else {
            Self::Default
        }
    }

    /// Stock `_get_schema_url`: the 1.11.0 schema for [`StabilityMode::Default`], otherwise
    /// `Schemas.V1_21_0`.
    pub fn schema_url(self) -> &'static str {
        match self {
            Self::Default => "https://opentelemetry.io/schemas/1.11.0",
            Self::Http | Self::HttpDup => "https://opentelemetry.io/schemas/1.21.0",
        }
    }
}

/// Attribute keys, with the values of the installed `opentelemetry.semconv` modules.
pub mod key {
    /// `http.scheme` (old).
    pub const HTTP_SCHEME: &str = "http.scheme";
    /// `url.scheme` (new).
    pub const URL_SCHEME: &str = "url.scheme";
    /// `http.host` (old).
    pub const HTTP_HOST: &str = "http.host";
    /// `server.address` (new).
    pub const SERVER_ADDRESS: &str = "server.address";
    /// `net.host.port` (old).
    pub const NET_HOST_PORT: &str = "net.host.port";
    /// `net.host.name` (old); only used to filter metric attributes, never emitted by ASGI.
    pub const NET_HOST_NAME: &str = "net.host.name";
    /// `server.port` (new).
    pub const SERVER_PORT: &str = "server.port";
    /// `http.flavor` (old).
    pub const HTTP_FLAVOR: &str = "http.flavor";
    /// `network.protocol.version` (new).
    pub const NETWORK_PROTOCOL_VERSION: &str = "network.protocol.version";
    /// `http.target` (old).
    pub const HTTP_TARGET: &str = "http.target";
    /// `url.path` (new).
    pub const URL_PATH: &str = "url.path";
    /// `url.query` (new).
    pub const URL_QUERY: &str = "url.query";
    /// `http.url` (old).
    pub const HTTP_URL: &str = "http.url";
    /// `http.method` (old).
    pub const HTTP_METHOD: &str = "http.method";
    /// `http.request.method` (new).
    pub const HTTP_REQUEST_METHOD: &str = "http.request.method";
    /// `http.request.method_original` (new).
    pub const HTTP_REQUEST_METHOD_ORIGINAL: &str = "http.request.method_original";
    /// `http.server_name` (old).
    pub const HTTP_SERVER_NAME: &str = "http.server_name";
    /// `http.user_agent` (old).
    pub const HTTP_USER_AGENT: &str = "http.user_agent";
    /// `user_agent.original` (new).
    pub const USER_AGENT_ORIGINAL: &str = "user_agent.original";
    /// `user_agent.synthetic.type`.
    pub const USER_AGENT_SYNTHETIC_TYPE: &str = "user_agent.synthetic.type";
    /// `net.peer.ip` (old).
    pub const NET_PEER_IP: &str = "net.peer.ip";
    /// `client.address` (new).
    pub const CLIENT_ADDRESS: &str = "client.address";
    /// `net.peer.port` (old).
    pub const NET_PEER_PORT: &str = "net.peer.port";
    /// `client.port` (new).
    pub const CLIENT_PORT: &str = "client.port";
    /// `http.status_code` (old).
    pub const HTTP_STATUS_CODE: &str = "http.status_code";
    /// `http.response.status_code` (new).
    pub const HTTP_RESPONSE_STATUS_CODE: &str = "http.response.status_code";
    /// `error.type` (new).
    pub const ERROR_TYPE: &str = "error.type";
    /// `http.route`.
    pub const HTTP_ROUTE: &str = "http.route";
    /// `asgi.event.type`.
    pub const ASGI_EVENT_TYPE: &str = "asgi.event.type";
    /// Prefix of captured request-header attributes, as built by stock `normalise_request_header_name`.
    pub const HTTP_REQUEST_HEADER_PREFIX: &str = "http.request.header.";
    /// Prefix of captured response-header attributes, as built by stock `normalise_response_header_name`.
    pub const HTTP_RESPONSE_HEADER_PREFIX: &str = "http.response.header.";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_flags_match_the_stock_truth_table() {
        assert!(StabilityMode::Default.report_old() && !StabilityMode::Default.report_new());
        assert!(!StabilityMode::Http.report_old() && StabilityMode::Http.report_new());
        assert!(StabilityMode::HttpDup.report_old() && StabilityMode::HttpDup.report_new());
    }

    #[test]
    fn opt_in_parsing() {
        use StabilityMode::{Default, Http, HttpDup};
        let cases = [
            (None, Default),
            (Some(""), Default),
            (Some("database"), Default),
            (Some("http"), Http),
            (Some(" http , database "), Http),
            (Some("HTTP"), Default),
            (Some("http/dup"), HttpDup),
            (Some("http,http/dup"), HttpDup),
            (Some("http/dup,http"), HttpDup),
            (Some("database/dup, http/dup"), HttpDup),
            (Some("https"), Default),
            (Some("http/dup2"), Default),
        ];
        for (value, mode) in cases {
            assert_eq!(StabilityMode::from_opt_in(value), mode, "{value:?}");
        }
    }

    #[test]
    fn schema_urls() {
        assert_eq!(
            StabilityMode::Default.schema_url(),
            "https://opentelemetry.io/schemas/1.11.0"
        );
        assert_eq!(
            StabilityMode::Http.schema_url(),
            "https://opentelemetry.io/schemas/1.21.0"
        );
        assert_eq!(
            StabilityMode::HttpDup.schema_url(),
            "https://opentelemetry.io/schemas/1.21.0"
        );
    }
}
