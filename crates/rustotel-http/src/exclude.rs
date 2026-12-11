// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Excluded URLs: `ExcludeList` and `parse_excluded_urls`.

use crate::pattern;
use crate::pystr::strip;

/// A set of simple patterns (see the crate docs) matched like stock `ExcludeList`, which is
/// `re.search` of `"|".join(patterns)` with no flags.
///
/// A simple pattern is a literal with optional `.*` ends, and a `.*` can always match nothing,
/// so a search is a plain case-sensitive substring test, valid for any URL text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excluder {
    literals: Vec<Box<str>>,
}

impl Excluder {
    /// Compiles `patterns`, or returns `None` when any of them is not simple and the caller must
    /// use Python's `re`. An empty slice gives an excluder that excludes nothing.
    pub fn compile(patterns: &[&str]) -> Option<Self> {
        patterns
            .iter()
            .map(|pattern| pattern::parse(pattern).map(|simple| Box::from(simple.literal)))
            .collect::<Option<Vec<_>>>()
            .map(|literals| Self { literals })
    }

    /// Whether the set has no patterns.
    pub fn is_empty(&self) -> bool {
        self.literals.is_empty()
    }

    /// Stock `ExcludeList.url_disabled`: some pattern occurs in `url`. A pattern that is the
    /// empty string, which a stray comma in the configuration produces, occurs everywhere.
    pub fn url_disabled(&self, url: &str) -> bool {
        self.literals.iter().any(|literal| url.contains(&**literal))
    }
}

/// The splitting of stock `parse_excluded_urls`, which `get_custom_headers` applies to its
/// environment variable too: split on `,` and strip every entry; empty text has no entries.
pub fn split_excluded_urls(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split(',').map(strip).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(patterns: &[&str]) -> Excluder {
        Excluder::compile(patterns).expect("simple patterns")
    }

    #[test]
    fn search_is_a_case_sensitive_substring() {
        let excluder = compile(&["healthz", "/metrics.*", ".*ready"]);
        assert!(excluder.url_disabled("http://h/healthz"));
        assert!(excluder.url_disabled("http://h/x/metrics?a=1"));
        assert!(excluder.url_disabled("/ready"));
        assert!(!excluder.url_disabled("/HEALTHZ"));
        assert!(!excluder.url_disabled("/other"));
    }

    #[test]
    fn empty_pattern_excludes_everything_and_no_pattern_nothing() {
        assert!(compile(&["a", ""]).url_disabled("zzz"));
        assert!(!compile(&[]).url_disabled("zzz"));
        assert!(compile(&[]).is_empty() && !compile(&["a"]).is_empty());
    }

    #[test]
    fn works_on_any_text() {
        assert!(compile(&["a"]).url_disabled("é\na\u{0}"));
        assert!(!compile(&["a"]).url_disabled("é\u{301}"));
    }

    #[test]
    fn non_simple_patterns_are_refused() {
        assert!(Excluder::compile(&["a", "^/x$"]).is_none());
        assert!(Excluder::compile(&["é"]).is_none());
        assert!(Excluder::compile(&["/users/\\d+"]).is_none());
    }

    #[test]
    fn splitting_follows_parse_excluded_urls() {
        assert_eq!(split_excluded_urls(""), Vec::<&str>::new());
        assert_eq!(split_excluded_urls("a"), ["a"]);
        assert_eq!(split_excluded_urls(" a , b,c "), ["a", "b", "c"]);
        assert_eq!(split_excluded_urls(","), ["", ""]);
        assert_eq!(split_excluded_urls("a,,b"), ["a", "", "b"]);
        assert_eq!(split_excluded_urls("\u{1c}a\u{3000},b"), ["a", "b"]);
        assert_eq!(split_excluded_urls(" "), [""]);
    }
}
