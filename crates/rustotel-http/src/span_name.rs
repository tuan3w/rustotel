// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Default span names of the ASGI, FastAPI and Starlette instrumentations.

use crate::method::{sanitize_method, OTHER};
use crate::pystr::strip;

/// A span name together with the `http.route` attribute value that goes with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteName {
    /// The span name.
    pub name: String,
    /// The `http.route` attribute; `None` when there is no route (stock: empty or absent).
    pub route: Option<String>,
}

/// `HTTP method` plus subject: `"{method} {subject}"`, the subject alone, or the method alone.
fn join(method: &str, subject: &str) -> String {
    match (method.is_empty(), subject.is_empty()) {
        (false, false) => format!("{method} {subject}"),
        (true, false) => subject.to_owned(),
        (_, true) => method.to_owned(),
    }
}

/// The method as the asgi and fastapi instrumentations name spans: stripped, sanitised, and
/// `_OTHER` reported as `HTTP`. An absent method is `""`, which sanitises to `_OTHER`.
fn named_method(method: Option<&str>, capture_all_methods: bool) -> String {
    let method = sanitize_method(strip(method.unwrap_or_default()), capture_all_methods);
    if method == OTHER {
        "HTTP".to_owned()
    } else {
        method.into_owned()
    }
}

/// The name part of the asgi `get_default_span_details`: `METHOD path`, the path alone (a
/// WebSocket), or the method alone. Both parts are stripped first; the path is not sanitised.
pub fn asgi_default_name(
    path: Option<&str>,
    method: Option<&str>,
    capture_all_methods: bool,
) -> String {
    let path = strip(path.unwrap_or_default());
    join(&named_method(method, capture_all_methods), path)
}

/// The fastapi `_get_default_span_details`: the method is stripped, sanitised and `_OTHER`
/// becomes `HTTP`; a non-empty `route` is also the `http.route` attribute.
pub fn fastapi_route_name(
    method: Option<&str>,
    route: Option<&str>,
    capture_all_methods: bool,
) -> RouteName {
    route_name(&named_method(method, capture_all_methods), route)
}

/// The starlette `_get_default_span_details`: unlike the fastapi one, the method is used as it
/// is, neither stripped nor sanitised.
pub fn starlette_route_name(method: Option<&str>, route: Option<&str>) -> RouteName {
    route_name(method.unwrap_or_default(), route)
}

fn route_name(method: &str, route: Option<&str>) -> RouteName {
    let route = route.filter(|route| !route.is_empty());
    RouteName {
        name: join(method, route.unwrap_or_default()),
        route: route.map(str::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asgi_names() {
        let name = |path, method| asgi_default_name(path, method, false);
        assert_eq!(name(Some("/a"), Some("get")), "GET /a");
        assert_eq!(name(Some(" /a "), Some(" GET ")), "GET /a");
        assert_eq!(name(Some("/a"), None), "HTTP /a");
        assert_eq!(name(Some("/ws"), Some("brew")), "HTTP /ws");
        assert_eq!(name(None, Some("post")), "POST");
        assert_eq!(name(Some("  "), Some("post")), "POST");
        assert_eq!(name(None, None), "HTTP");
        assert_eq!(name(Some(""), Some("")), "HTTP");
    }

    #[test]
    fn asgi_names_with_all_methods_captured() {
        assert_eq!(asgi_default_name(Some("/a"), Some("brew"), true), "BREW /a");
        assert_eq!(asgi_default_name(Some("/a"), Some(""), true), "/a");
        assert_eq!(asgi_default_name(None, None, true), "");
        assert_eq!(asgi_default_name(None, Some("_other"), true), "HTTP");
    }

    #[test]
    fn strip_uses_python_whitespace() {
        assert_eq!(
            asgi_default_name(Some("\u{1c}/a\u{1f}"), Some("\u{1c}get"), false),
            "GET /a"
        );
    }

    #[test]
    fn fastapi_names() {
        let route = |method, route| fastapi_route_name(method, route, false);
        assert_eq!(
            route(Some("get"), Some("/items/{id}")),
            RouteName {
                name: "GET /items/{id}".to_owned(),
                route: Some("/items/{id}".to_owned())
            }
        );
        assert_eq!(route(Some(" brew "), Some("/r")).name, "HTTP /r");
        assert_eq!(route(None, Some("/ws")).name, "HTTP /ws");
        let none = route(Some("post"), None);
        assert_eq!((none.name.as_str(), none.route), ("POST", None));
        let empty = route(Some("post"), Some(""));
        assert_eq!((empty.name.as_str(), empty.route), ("POST", None));
        assert_eq!(fastapi_route_name(Some("brew"), None, true).name, "BREW");
    }

    #[test]
    fn starlette_names_keep_the_raw_method() {
        let named = starlette_route_name(Some("get"), Some("/r"));
        assert_eq!(named.name, "get /r");
        assert_eq!(named.route.as_deref(), Some("/r"));
        assert_eq!(starlette_route_name(Some(" X "), Some("/r")).name, " X  /r");
        assert_eq!(starlette_route_name(None, Some("/ws")).name, "/ws");
        assert_eq!(starlette_route_name(Some("get"), None).name, "get");
        assert_eq!(starlette_route_name(None, None).name, "");
        assert_eq!(starlette_route_name(Some("get"), Some("")).route, None);
    }
}
