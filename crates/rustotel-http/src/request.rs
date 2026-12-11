// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Server request attributes: `get_host_port_url_tuple` and `collect_request_attributes`.

use std::borrow::Cow;

use crate::attrs::{AttrValue, Attributes};
use crate::method::sanitize_method;
use crate::pystr::{strip, strip_cow, unquote};
use crate::redact::{needs_python_redaction, redact_query_string};
use crate::semconv::{key, StabilityMode};
use crate::user_agent::synthetic_type;

/// The `server` entry of an ASGI scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerAddr<'a> {
    /// The host, or the socket path of a unix-domain server.
    pub host: &'a str,
    /// The port; `None` is a unix-domain server, whose stock port is Python `None` and is
    /// formatted as the text `None`.
    pub port: Option<i64>,
}

/// The `client` entry of an ASGI scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientAddr<'a> {
    /// The client address; `None` when the server does not know it.
    pub host: Option<&'a str>,
    /// The client port.
    pub port: Option<i64>,
}

/// The fields of an ASGI HTTP/WebSocket scope that the stock attribute collection reads.
///
/// `None` means the key is absent from the scope, which matters for the keys with a stock
/// default (`scheme`, `server`, `path`).
#[derive(Debug, Clone, Copy, Default)]
pub struct RequestView<'a> {
    /// `scope["scheme"]`.
    pub scheme: Option<&'a str>,
    /// `scope["server"]`.
    pub server: Option<ServerAddr<'a>>,
    /// `scope["http_version"]`.
    pub http_version: Option<&'a str>,
    /// `scope["path"]`.
    pub path: Option<&'a str>,
    /// `scope["query_string"]`, already UTF-8 decoded.
    pub query_string: Option<&'a str>,
    /// `scope["method"]`.
    pub method: Option<&'a str>,
    /// Every decoded `host` header value, in order.
    pub hosts: &'a [&'a str],
    /// The first decoded `user-agent` header value.
    pub user_agent: Option<&'a str>,
    /// `scope["client"]`.
    pub client: Option<ClientAddr<'a>>,
}

/// The result of [`host_port_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPortUrl {
    /// Stock quirk kept as is: the server host followed by `:port` unless the port is 80.
    pub server_host: String,
    /// The server port; `None` is a unix-domain server.
    pub port: Option<i64>,
    /// `scheme://host` plus the path; the first `host` header wins over the server address.
    pub url: String,
}

const DEFAULT_SERVER: ServerAddr<'static> = ServerAddr {
    host: "0.0.0.0",
    port: Some(80),
};
const DEFAULT_PORT: i64 = 80;

/// Stock `get_host_port_url_tuple`.
///
/// A missing server defaults to `0.0.0.0:80`; the scheme defaults to `http` and the path to the
/// empty string. A port other than 80 (including the unix-domain `None`) is appended as
/// `:port`.
pub fn host_port_url(view: &RequestView<'_>) -> HostPortUrl {
    let (server_host, port) = server_parts(view);
    let url = build_url(view, &server_host, None);
    HostPortUrl {
        server_host: server_host.into_owned(),
        port,
        url,
    }
}

fn server_parts<'a>(view: &RequestView<'a>) -> (Cow<'a, str>, Option<i64>) {
    let server = view.server.unwrap_or(DEFAULT_SERVER);
    let host = if server.port == Some(DEFAULT_PORT) {
        Cow::Borrowed(server.host)
    } else {
        Cow::Owned(match server.port {
            Some(port) => format!("{}:{port}", server.host),
            None => format!("{}:None", server.host),
        })
    };
    (host, server.port)
}

/// The URL of `get_host_port_url_tuple`, with the `urllib.parse.unquote`-ed `query` (already
/// redacted) appended the way `collect_request_attributes` does.
fn build_url(view: &RequestView<'_>, server_host: &str, query: Option<&str>) -> String {
    let url_host = view.hosts.first().copied().unwrap_or(server_host);
    let scheme = view.scheme.unwrap_or("http");
    let path = view.path.unwrap_or_default();
    let query_len = query.map_or(0, |query| query.len() + 1);
    let mut url = String::with_capacity(scheme.len() + 3 + url_host.len() + path.len() + query_len);
    url.push_str(scheme);
    url.push_str("://");
    url.push_str(url_host);
    url.push_str(path);
    if let Some(query) = query {
        url.push('?');
        url.push_str(&unquote(query));
    }
    url
}

fn push_dual<'a>(
    attrs: &mut Attributes<'a>,
    mode: StabilityMode,
    old: &'static str,
    new: &'static str,
    value: AttrValue<'a>,
) {
    if mode.report_old() && mode.report_new() {
        attrs.push(old, value.clone());
        attrs.push(new, value);
    } else if mode.report_old() {
        attrs.push(old, value);
    } else {
        attrs.push(new, value);
    }
}

fn push_dual_str<'a>(
    attrs: &mut Attributes<'a>,
    mode: StabilityMode,
    old: &'static str,
    new: &'static str,
    value: impl Into<Cow<'a, str>>,
) {
    let value = value.into();
    if !value.is_empty() {
        push_dual(attrs, mode, old, new, AttrValue::Str(value));
    }
}

/// Stock `set_int_attribute`: a falsy (zero or absent) port sets nothing.
fn push_dual_port(
    attrs: &mut Attributes<'_>,
    mode: StabilityMode,
    old: &'static str,
    new: &'static str,
    port: Option<i64>,
) {
    if let Some(port) = port.filter(|&port| port != 0) {
        push_dual(attrs, mode, old, new, AttrValue::Int(port));
    }
}

fn push_method<'a>(
    attrs: &mut Attributes<'a>,
    mode: StabilityMode,
    method: &'a str,
    capture_all_methods: bool,
) {
    let original = strip(method);
    let normalized = strip_cow(sanitize_method(method, capture_all_methods));
    if mode.report_new() && original != normalized && !original.is_empty() {
        attrs.push(key::HTTP_REQUEST_METHOD_ORIGINAL, original);
    }
    push_dual_str(
        attrs,
        mode,
        key::HTTP_METHOD,
        key::HTTP_REQUEST_METHOD,
        normalized,
    );
}

fn push_target<'a>(
    attrs: &mut Attributes<'a>,
    mode: StabilityMode,
    path: &'a str,
    query: Option<Cow<'a, str>>,
) {
    if mode.report_old() {
        attrs.push(key::HTTP_TARGET, path);
    }
    if mode.report_new() {
        attrs.push(key::URL_PATH, path);
        if let Some(query) = query {
            attrs.push(key::URL_QUERY, query);
        }
    }
}

fn push_client<'a>(attrs: &mut Attributes<'a>, mode: StabilityMode, client: ClientAddr<'a>) {
    push_dual_str(
        attrs,
        mode,
        key::NET_PEER_IP,
        key::CLIENT_ADDRESS,
        client.host.unwrap_or_default(),
    );
    push_dual_port(
        attrs,
        mode,
        key::NET_PEER_PORT,
        key::CLIENT_PORT,
        client.port,
    );
}

fn push_headers<'a>(attrs: &mut Attributes<'a>, mode: StabilityMode, view: &RequestView<'a>) {
    if let (true, Some(first)) = (mode.report_old(), view.hosts.first()) {
        let name = match view.hosts {
            [_] => Cow::Borrowed(*first),
            hosts => Cow::Owned(hosts.join(",")),
        };
        // Stock assigns the dict entry directly, so an empty value is kept.
        attrs.push(key::HTTP_SERVER_NAME, name);
    }
    if let Some(user_agent) = view.user_agent {
        push_dual_str(
            attrs,
            mode,
            key::HTTP_USER_AGENT,
            key::USER_AGENT_ORIGINAL,
            user_agent,
        );
        if let Some(synthetic) = synthetic_type(user_agent) {
            attrs.push(key::USER_AGENT_SYNTHETIC_TYPE, synthetic);
        }
    }
}

/// Stock `collect_request_attributes`, quirks included.
///
/// * `server.address` and `http.host` carry `host[:port]`, and `http.target` carries the path
///   without the query.
/// * `http.url` exists only when the old convention is reported; `url.full` is never set. Its
///   value is the URL with the `urllib.parse.unquote`-ed query appended, redacted by stock
///   `redact_url`.
/// * The query is redacted by `redact_query_string` before it is unquoted, and the redacted
///   text is also `url.query`. `redact_url` is called only when [`needs_python_redaction`] says the URL may
///   change; its error is returned unchanged.
/// * Empty strings and a zero port are skipped (`set_string_attribute`, `set_int_attribute`),
///   except `http.server_name`, which stock assigns unconditionally.
/// * `http.request.method_original` is set, for the new convention only, when the stripped
///   original method differs from the sanitised one.
///
/// Attributes are returned in stock insertion order.
pub fn collect_request_attributes<'a, E>(
    view: &RequestView<'a>,
    mode: StabilityMode,
    capture_all_methods: bool,
    redact_url: impl FnOnce(&str) -> Result<String, E>,
) -> Result<Attributes<'a>, E> {
    let query = view
        .query_string
        .filter(|query| !query.is_empty())
        .map(redact_query_string);
    let (server_host, port) = server_parts(view);
    // Only the old convention reports the URL, so the new one never pays for building it.
    let url = mode
        .report_old()
        .then(|| build_url(view, &server_host, query.as_deref()));

    let mut attrs = Attributes::with_capacity(16);
    push_dual_str(
        &mut attrs,
        mode,
        key::HTTP_SCHEME,
        key::URL_SCHEME,
        view.scheme.unwrap_or_default(),
    );
    push_dual_str(
        &mut attrs,
        mode,
        key::HTTP_HOST,
        key::SERVER_ADDRESS,
        server_host,
    );
    push_dual_port(&mut attrs, mode, key::NET_HOST_PORT, key::SERVER_PORT, port);
    push_dual_str(
        &mut attrs,
        mode,
        key::HTTP_FLAVOR,
        key::NETWORK_PROTOCOL_VERSION,
        view.http_version.unwrap_or_default(),
    );
    if let Some(path) = view.path.filter(|path| !path.is_empty()) {
        push_target(&mut attrs, mode, path, query);
    }
    if let Some(url) = url {
        let url = if needs_python_redaction(&url) {
            redact_url(&url)?
        } else {
            url
        };
        attrs.push(key::HTTP_URL, url);
    }
    if let Some(method) = view.method.filter(|method| !method.is_empty()) {
        push_method(&mut attrs, mode, method, capture_all_methods);
    }
    push_headers(&mut attrs, mode, view);
    if let Some(client) = view.client {
        push_client(&mut attrs, mode, client);
    }
    Ok(attrs)
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::*;

    fn run(view: &RequestView<'_>, mode: StabilityMode) -> Attributes<'static> {
        let attrs =
            collect_request_attributes::<Infallible>(view, mode, false, |url| Ok(url.to_owned()))
                .unwrap_or_else(|never| match never {});
        let mut owned = Attributes::new();
        for (key, value) in attrs.into_vec() {
            match value {
                AttrValue::Str(text) => owned.push(key, text.into_owned()),
                AttrValue::Int(value) => owned.push(key, value),
            }
        }
        owned
    }

    /// Integers are rendered as `#n` so that string and integer values stay distinguishable.
    fn collect(view: &RequestView<'_>, mode: StabilityMode) -> Vec<(&'static str, String)> {
        run(view, mode)
            .iter()
            .map(|(k, v)| {
                let text = match v {
                    AttrValue::Str(text) => text.to_string(),
                    AttrValue::Int(value) => format!("#{value}"),
                };
                (*k, text)
            })
            .collect()
    }

    fn full_view() -> RequestView<'static> {
        RequestView {
            scheme: Some("https"),
            server: Some(ServerAddr {
                host: "example.org",
                port: Some(8443),
            }),
            http_version: Some("1.1"),
            path: Some("/items/1"),
            query_string: Some("a=%C3%A9&b=2"),
            method: Some("get"),
            hosts: &["api.example.org", "second.example.org"],
            user_agent: Some("Mozilla Googlebot"),
            client: Some(ClientAddr {
                host: Some("10.0.0.1"),
                port: Some(5555),
            }),
        }
    }

    #[test]
    fn host_port_url_defaults() {
        let result = host_port_url(&RequestView::default());
        assert_eq!(result.server_host, "0.0.0.0");
        assert_eq!(result.port, Some(80));
        assert_eq!(result.url, "http://0.0.0.0");
    }

    #[test]
    fn host_port_url_formats_ports_and_prefers_the_host_header() {
        let mut view = full_view();
        let result = host_port_url(&view);
        assert_eq!(result.server_host, "example.org:8443");
        assert_eq!(result.url, "https://api.example.org/items/1");
        view.hosts = &[];
        assert_eq!(host_port_url(&view).url, "https://example.org:8443/items/1");
        view.server = Some(ServerAddr {
            host: "/run/app.sock",
            port: None,
        });
        let unix = host_port_url(&view);
        assert_eq!(unix.server_host, "/run/app.sock:None");
        assert_eq!(unix.port, None);
        assert_eq!(unix.url, "https:///run/app.sock:None/items/1");
        view.server = Some(ServerAddr {
            host: "h",
            port: Some(80),
        });
        assert_eq!(host_port_url(&view).server_host, "h");
    }

    #[test]
    fn default_mode_emits_old_keys_in_stock_order() {
        assert_eq!(
            collect(&full_view(), StabilityMode::Default),
            [
                (key::HTTP_SCHEME, "https".to_owned()),
                (key::HTTP_HOST, "example.org:8443".to_owned()),
                (key::NET_HOST_PORT, "#8443".to_owned()),
                (key::HTTP_FLAVOR, "1.1".to_owned()),
                (key::HTTP_TARGET, "/items/1".to_owned()),
                (
                    key::HTTP_URL,
                    "https://api.example.org/items/1?a=é&b=2".to_owned()
                ),
                (key::HTTP_METHOD, "GET".to_owned()),
                (
                    key::HTTP_SERVER_NAME,
                    "api.example.org,second.example.org".to_owned()
                ),
                (key::HTTP_USER_AGENT, "Mozilla Googlebot".to_owned()),
                (key::USER_AGENT_SYNTHETIC_TYPE, "bot".to_owned()),
                (key::NET_PEER_IP, "10.0.0.1".to_owned()),
                (key::NET_PEER_PORT, "#5555".to_owned()),
            ]
        );
    }

    #[test]
    fn http_mode_emits_new_keys_only() {
        assert_eq!(
            collect(&full_view(), StabilityMode::Http),
            [
                (key::URL_SCHEME, "https".to_owned()),
                (key::SERVER_ADDRESS, "example.org:8443".to_owned()),
                (key::SERVER_PORT, "#8443".to_owned()),
                (key::NETWORK_PROTOCOL_VERSION, "1.1".to_owned()),
                (key::URL_PATH, "/items/1".to_owned()),
                (key::URL_QUERY, "a=%C3%A9&b=2".to_owned()),
                (key::HTTP_REQUEST_METHOD_ORIGINAL, "get".to_owned()),
                (key::HTTP_REQUEST_METHOD, "GET".to_owned()),
                (key::USER_AGENT_ORIGINAL, "Mozilla Googlebot".to_owned()),
                (key::USER_AGENT_SYNTHETIC_TYPE, "bot".to_owned()),
                (key::CLIENT_ADDRESS, "10.0.0.1".to_owned()),
                (key::CLIENT_PORT, "#5555".to_owned()),
            ]
        );
    }

    #[test]
    fn dup_mode_emits_old_then_new_per_group() {
        let keys: Vec<_> = collect(&full_view(), StabilityMode::HttpDup)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(
            keys,
            [
                key::HTTP_SCHEME,
                key::URL_SCHEME,
                key::HTTP_HOST,
                key::SERVER_ADDRESS,
                key::NET_HOST_PORT,
                key::SERVER_PORT,
                key::HTTP_FLAVOR,
                key::NETWORK_PROTOCOL_VERSION,
                key::HTTP_TARGET,
                key::URL_PATH,
                key::URL_QUERY,
                key::HTTP_URL,
                key::HTTP_REQUEST_METHOD_ORIGINAL,
                key::HTTP_METHOD,
                key::HTTP_REQUEST_METHOD,
                key::HTTP_SERVER_NAME,
                key::HTTP_USER_AGENT,
                key::USER_AGENT_ORIGINAL,
                key::USER_AGENT_SYNTHETIC_TYPE,
                key::NET_PEER_IP,
                key::CLIENT_ADDRESS,
                key::NET_PEER_PORT,
                key::CLIENT_PORT,
            ]
        );
    }

    #[test]
    fn empty_view_still_reports_the_default_server_and_url() {
        assert_eq!(
            collect(&RequestView::default(), StabilityMode::Default),
            [
                (key::HTTP_HOST, "0.0.0.0".to_owned()),
                (key::NET_HOST_PORT, "#80".to_owned()),
                (key::HTTP_URL, "http://0.0.0.0".to_owned()),
            ]
        );
    }

    #[test]
    fn falsy_values_are_skipped_but_server_name_is_not() {
        let view = RequestView {
            scheme: Some(""),
            server: Some(ServerAddr {
                host: "",
                port: Some(80),
            }),
            http_version: Some(""),
            path: Some(""),
            query_string: Some(""),
            method: Some("  "),
            hosts: &[""],
            user_agent: Some(""),
            client: Some(ClientAddr {
                host: Some(""),
                port: Some(0),
            }),
        };
        assert_eq!(
            collect(&view, StabilityMode::HttpDup),
            [
                (key::NET_HOST_PORT, "#80".to_owned()),
                (key::SERVER_PORT, "#80".to_owned()),
                (key::HTTP_URL, "://".to_owned()),
                (key::HTTP_METHOD, "_OTHER".to_owned()),
                (key::HTTP_REQUEST_METHOD, "_OTHER".to_owned()),
                (key::HTTP_SERVER_NAME, String::new()),
            ]
        );
    }

    #[test]
    fn unix_server_port_none_is_formatted_and_not_an_attribute() {
        let view = RequestView {
            server: Some(ServerAddr {
                host: "/s.sock",
                port: None,
            }),
            ..RequestView::default()
        };
        assert_eq!(
            collect(&view, StabilityMode::Http),
            [(key::SERVER_ADDRESS, "/s.sock:None".to_owned())]
        );
    }

    #[test]
    fn method_original_follows_the_stock_rules() {
        let method = |m| RequestView {
            method: Some(m),
            ..RequestView::default()
        };
        let has_original = |m, all| {
            let view = method(m);
            let attrs =
                collect_request_attributes::<Infallible>(&view, StabilityMode::Http, all, |url| {
                    Ok(url.to_owned())
                })
                .unwrap_or_else(|never| match never {});
            (
                attrs
                    .get(key::HTTP_REQUEST_METHOD_ORIGINAL)
                    .and_then(AttrValue::as_str)
                    .map(str::to_owned),
                attrs
                    .get(key::HTTP_REQUEST_METHOD)
                    .and_then(AttrValue::as_str)
                    .map(str::to_owned),
            )
        };
        assert_eq!(has_original("GET", false), (None, Some("GET".to_owned())));
        assert_eq!(
            has_original("get", false),
            (Some("get".to_owned()), Some("GET".to_owned()))
        );
        assert_eq!(
            has_original(" GET ", false),
            (Some("GET".to_owned()), Some("_OTHER".to_owned()))
        );
        assert_eq!(
            has_original(" get ", true),
            (Some("get".to_owned()), Some("GET".to_owned()))
        );
        assert_eq!(has_original("\u{1c}", true), (None, None));
    }

    #[test]
    fn the_query_is_redacted_before_it_is_unquoted() {
        let view = RequestView {
            query_string: Some("X-Amz-Signature=a%26b%3Dc&foo=b%61r"),
            ..full_view()
        };
        let value = |mode, wanted| {
            collect(&view, mode)
                .into_iter()
                .find_map(|(key, value)| (key == wanted).then_some(value))
        };
        assert_eq!(
            value(StabilityMode::Http, key::URL_QUERY).as_deref(),
            Some("X-Amz-Signature=REDACTED&foo=b%61r")
        );
        assert_eq!(
            value(StabilityMode::Default, key::HTTP_URL).as_deref(),
            Some("https://api.example.org/items/1?X-Amz-Signature=REDACTED&foo=bar")
        );
        assert_eq!(value(StabilityMode::Http, key::HTTP_URL), None);
    }

    #[test]
    fn redaction_runs_only_when_needed_and_errors_propagate() {
        let mut view = full_view();
        view.hosts = &["user:pw@host"];
        let called = std::cell::Cell::new(0);
        let attrs =
            collect_request_attributes::<Infallible>(&view, StabilityMode::Default, false, |url| {
                called.set(called.get() + 1);
                Ok(format!("<{url}>"))
            })
            .unwrap_or_else(|never| match never {});
        assert_eq!(called.get(), 1);
        assert_eq!(
            attrs.get(key::HTTP_URL).and_then(AttrValue::as_str),
            Some("<https://user:pw@host/items/1?a=é&b=2>")
        );

        view.hosts = &["host"];
        let plain =
            collect_request_attributes::<()>(&view, StabilityMode::Default, false, |_| Err(()));
        assert!(plain.is_ok());
        view.hosts = &["u@host"];
        let failed =
            collect_request_attributes::<&str>(&view, StabilityMode::Default, false, |_| {
                Err("boom")
            });
        assert_eq!(failed.err(), Some("boom"));
        let new_only =
            collect_request_attributes::<()>(&view, StabilityMode::Http, false, |_| Err(()));
        assert!(
            new_only.is_ok(),
            "redaction is an old-convention concern only"
        );
    }

    #[test]
    fn single_host_is_borrowed_for_server_name() {
        let view = RequestView {
            hosts: &["only"],
            ..RequestView::default()
        };
        let attrs =
            collect_request_attributes::<Infallible>(&view, StabilityMode::Default, false, |u| {
                Ok(u.to_owned())
            })
            .unwrap_or_else(|never| match never {});
        assert!(matches!(
            attrs.get(key::HTTP_SERVER_NAME),
            Some(AttrValue::Str(Cow::Borrowed("only")))
        ));
    }
}
