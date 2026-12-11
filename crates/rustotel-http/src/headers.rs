// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Header capture: name matching, value redaction and attribute names.

use std::borrow::Cow;

use crate::pattern::{self, contains_ci, ends_with_ci, starts_with_ci};
use crate::semconv::key;

/// The value stock `SanitizeValue` substitutes for a sensitive header.
const REDACTED: &str = "[REDACTED]";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    literal: Box<str>,
    leading_wildcard: bool,
    trailing_wildcard: bool,
}

impl Entry {
    fn full_match(&self, name: &str) -> bool {
        match (self.leading_wildcard, self.trailing_wildcard) {
            (false, false) => name.eq_ignore_ascii_case(&self.literal),
            (true, false) => ends_with_ci(name, &self.literal),
            (false, true) => starts_with_ci(name, &self.literal),
            (true, true) => contains_ci(name, &self.literal),
        }
    }
}

/// A set of simple header-name patterns (see the crate docs), matched like
/// `re.compile("|".join(patterns), re.IGNORECASE)`.
///
/// An empty set matches nothing: the stock code checks for an empty list before it ever
/// compiles a regex. Both matchers are only valid for names accepted by [`is_matchable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamePatterns {
    entries: Vec<Entry>,
}

impl NamePatterns {
    /// Compiles `patterns`, or returns `None` when any of them is not simple and the caller must
    /// use Python's `re`.
    pub fn compile(patterns: &[&str]) -> Option<Self> {
        patterns
            .iter()
            .map(|pattern| {
                pattern::parse(pattern).map(|simple| Entry {
                    literal: simple.literal.into(),
                    leading_wildcard: simple.leading_wildcard,
                    trailing_wildcard: simple.trailing_wildcard,
                })
            })
            .collect::<Option<Vec<_>>>()
            .map(|entries| Self { entries })
    }

    /// Whether the set has no patterns.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `regex.fullmatch(name)`: some pattern matches the whole name, ignoring ASCII case.
    pub fn full_match(&self, name: &str) -> bool {
        self.entries.iter().any(|entry| entry.full_match(name))
    }

    /// `regex.search(name)`: some pattern's literal occurs anywhere in the name, ignoring ASCII
    /// case. A wildcard cannot change that, and an empty literal occurs everywhere.
    pub fn search(&self, name: &str) -> bool {
        self.entries
            .iter()
            .any(|entry| contains_ci(name, &entry.literal))
    }
}

/// Whether [`NamePatterns`] may be used on `name`: ASCII (`re.IGNORECASE` folds Unicode, so
/// the Rust ASCII comparison could disagree) and free of `\n` (which `.` does not match).
/// Otherwise the caller uses Python's `re`.
pub fn is_matchable(name: &str) -> bool {
    name.is_ascii() && !name.contains('\n')
}

/// Stock `SanitizeValue.sanitize_header_value`: `[REDACTED]` when `sanitize` is present and
/// finds the header name, `value` otherwise. Never allocates.
pub fn redact_value<'v>(
    sanitize: Option<&NamePatterns>,
    header: &str,
    value: &'v str,
) -> Cow<'v, str> {
    if sanitize.is_some_and(|patterns| patterns.search(header)) {
        Cow::Borrowed(REDACTED)
    } else {
        Cow::Borrowed(value)
    }
}

fn attribute_name(prefix: &str, header: &str) -> String {
    let mut name = String::with_capacity(prefix.len() + header.len());
    name.push_str(prefix);
    if header.is_ascii() {
        name.extend(header.chars().map(|c| match c {
            '-' => '_',
            c => c.to_ascii_lowercase(),
        }));
    } else {
        name.push_str(&header.to_lowercase().replace('-', "_"));
    }
    name
}

/// Stock `normalise_request_header_name`: `http.request.header.` plus the lower-cased name with
/// `-` replaced by `_`.
pub fn normalise_request_header_name(header: &str) -> String {
    attribute_name(key::HTTP_REQUEST_HEADER_PREFIX, header)
}

/// Stock `normalise_response_header_name`: `http.response.header.` plus the lower-cased name
/// with `-` replaced by `_`.
pub fn normalise_response_header_name(header: &str) -> String {
    attribute_name(key::HTTP_RESPONSE_HEADER_PREFIX, header)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(patterns: &[&str]) -> NamePatterns {
        NamePatterns::compile(patterns).expect("simple patterns")
    }

    #[test]
    fn full_match_per_wildcard_shape() {
        let set = compile(&["content-type"]);
        assert!(set.full_match("Content-Type"));
        assert!(!set.full_match("x-content-type"));
        assert!(!set.full_match("content-type-x"));
        let leading = compile(&[".*type"]);
        assert!(leading.full_match("Content-TYPE") && leading.full_match("type"));
        assert!(!leading.full_match("typed"));
        let trailing = compile(&["x-.*"]);
        assert!(trailing.full_match("X-Anything") && trailing.full_match("x-"));
        assert!(!trailing.full_match("ax-b"));
        let both = compile(&[".*session.*"]);
        assert!(both.full_match("x-Session-id") && both.full_match("session"));
        assert!(!both.full_match("sess"));
    }

    #[test]
    fn any_pattern_may_match_and_empty_patterns_behave_like_re() {
        let set = compile(&["a", "b.*"]);
        assert!(set.full_match("A") && set.full_match("bz"));
        assert!(!set.full_match("c"));
        assert!(compile(&[".*"]).full_match("anything"));
        let empty_pattern = compile(&[""]);
        assert!(empty_pattern.full_match("") && !empty_pattern.full_match("a"));
        assert!(empty_pattern.search("a"));
        assert!(!compile(&[]).full_match("") && !compile(&[]).search("a"));
        assert!(compile(&[]).is_empty() && !set.is_empty());
    }

    #[test]
    fn search_is_a_case_insensitive_substring_regardless_of_wildcards() {
        let set = compile(&["set-cookie", "token.*"]);
        assert!(set.search("X-Set-Cookie-2") && set.search("my-TOKEN"));
        assert!(!set.search("cookie"));
        assert!(compile(&[".*auth"]).search("authorization"));
    }

    #[test]
    fn non_simple_patterns_are_refused_as_a_whole() {
        assert!(NamePatterns::compile(&["a", "b+"]).is_none());
        assert!(NamePatterns::compile(&["(a)"]).is_none());
        assert!(NamePatterns::compile(&["a|b"]).is_none());
    }

    #[test]
    fn matchable_names_are_ascii_without_newline() {
        assert!(is_matchable("Content-Type") && is_matchable(""));
        assert!(!is_matchable("é") && !is_matchable("a\nb"));
        assert!(is_matchable("a\rb"));
    }

    #[test]
    fn redact_value_replaces_only_when_the_header_is_found() {
        let set = compile(&[".*session.*", "set-cookie"]);
        assert_eq!(redact_value(Some(&set), "X-Session", "v"), "[REDACTED]");
        assert_eq!(redact_value(Some(&set), "Set-Cookie", "v"), "[REDACTED]");
        assert_eq!(redact_value(Some(&set), "Accept", "v"), "v");
        assert_eq!(redact_value(None, "X-Session", "v"), "v");
        assert!(matches!(
            redact_value(Some(&set), "Accept", "v"),
            Cow::Borrowed("v")
        ));
    }

    #[test]
    fn attribute_names_are_lower_snake_with_the_prefix() {
        assert_eq!(
            normalise_request_header_name("Content-Type"),
            "http.request.header.content_type"
        );
        assert_eq!(
            normalise_response_header_name("X-A-B"),
            "http.response.header.x_a_b"
        );
        assert_eq!(normalise_request_header_name(""), "http.request.header.");
        assert_eq!(
            normalise_request_header_name("ÀB-ΑΣ"),
            "http.request.header.àb_ας"
        );
    }
}
