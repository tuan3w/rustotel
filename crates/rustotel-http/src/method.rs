// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! HTTP method sanitisation.

use std::borrow::Cow;
use std::ffi::OsStr;

const CAPTURE_ALL_METHODS_ENV: &str = "OTEL_PYTHON_INSTRUMENTATION_HTTP_CAPTURE_ALL_METHODS";

/// The method every unknown method is reported as.
pub(crate) const OTHER: &str = "_OTHER";

/// RFC 9110, RFC 5789 and the `QUERY` method: the list in stock `sanitize_method`.
const KNOWN: [&str; 10] = [
    "GET", "HEAD", "POST", "PUT", "DELETE", "CONNECT", "OPTIONS", "TRACE", "PATCH", "QUERY",
];

/// Whether `OTEL_PYTHON_INSTRUMENTATION_HTTP_CAPTURE_ALL_METHODS` is set to a non-empty value.
///
/// Stock `sanitize_method` evaluates the truthiness of the variable on every call, so the glue
/// does too.
pub fn capture_all_methods_from_env() -> bool {
    std::env::var_os(CAPTURE_ALL_METHODS_ENV).is_some_and(|value| value != OsStr::new(""))
}

/// Stock `sanitize_method`: the upper-cased method when it is a known method or
/// `capture_all_methods` is set, `_OTHER` otherwise.
///
/// Stock `str.upper()` maps some non-ASCII characters to ASCII (`ı` to `I`, `ſ` to `S`), so
/// non-ASCII input is upper-cased before it is compared with the known list. Rust and Python
/// upper-case with the same full Unicode mapping; they can only disagree on characters assigned
/// after Unicode 15.1.
pub fn sanitize_method(method: &str, capture_all_methods: bool) -> Cow<'_, str> {
    if method.is_ascii() {
        if let Some(known) = KNOWN
            .iter()
            .find(|known| known.eq_ignore_ascii_case(method))
        {
            return Cow::Borrowed(known);
        }
        if !capture_all_methods {
            return Cow::Borrowed(OTHER);
        }
        return if method.bytes().any(|b| b.is_ascii_lowercase()) {
            Cow::Owned(method.to_ascii_uppercase())
        } else {
            Cow::Borrowed(method)
        };
    }
    let upper = method.to_uppercase();
    if capture_all_methods || KNOWN.contains(&upper.as_str()) {
        Cow::Owned(upper)
    } else {
        Cow::Borrowed(OTHER)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_methods_are_upper_cased_without_allocating() {
        for known in KNOWN {
            for variant in [known.to_owned(), known.to_ascii_lowercase()] {
                assert!(matches!(sanitize_method(&variant, false), Cow::Borrowed(m) if m == known));
            }
        }
        assert_eq!(sanitize_method("gEt", false), "GET");
    }

    #[test]
    fn unknown_methods_become_other_unless_everything_is_captured() {
        assert_eq!(sanitize_method("brew", false), OTHER);
        assert_eq!(sanitize_method("", false), OTHER);
        assert_eq!(sanitize_method(" GET", false), OTHER);
        assert_eq!(sanitize_method("brew", true), "BREW");
        assert_eq!(sanitize_method("", true), "");
        assert_eq!(sanitize_method(" get", true), " GET");
    }

    #[test]
    fn capture_all_returns_already_upper_case_input_borrowed() {
        assert!(matches!(
            sanitize_method("BREW", true),
            Cow::Borrowed("BREW")
        ));
        assert!(matches!(sanitize_method("brew", true), Cow::Owned(_)));
    }

    #[test]
    fn non_ascii_uses_full_unicode_upper_casing() {
        assert_eq!(sanitize_method("poſt", false), "POST");
        assert_eq!(sanitize_method("gıt", false), OTHER);
        assert_eq!(sanitize_method("ıpatch", false), OTHER);
        assert_eq!(sanitize_method("straße", true), "STRASSE");
        assert_eq!(sanitize_method("straße", false), OTHER);
    }
}
