// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Recognition of the regex subset that can be matched without a regex engine.

/// The characters that are special in a Python regex outside a character class.
const METACHARACTERS: &str = ".^$*+?{}[]\\|()";

/// A parsed simple pattern: `[.*]literal[.*]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Simple<'p> {
    /// The text between the optional wildcards.
    pub(crate) literal: &'p str,
    /// A leading `.*` was present.
    pub(crate) leading_wildcard: bool,
    /// A trailing `.*` was present.
    pub(crate) trailing_wildcard: bool,
}

/// Parses `pattern` as a simple pattern, or `None` when it needs a real regex engine.
///
/// The literal may only hold printable ASCII that is not a metacharacter, so a `.` anywhere but
/// in the two wildcards makes a pattern non-simple, as does any escape, class, group,
/// quantifier or alternation.
pub(crate) fn parse(pattern: &str) -> Option<Simple<'_>> {
    let (leading_wildcard, rest) = match pattern.strip_prefix(".*") {
        Some(rest) => (true, rest),
        None => (false, pattern),
    };
    let (trailing_wildcard, literal) = match rest.strip_suffix(".*") {
        Some(literal) => (true, literal),
        None => (false, rest),
    };
    literal.bytes().all(is_literal).then_some(Simple {
        literal,
        leading_wildcard,
        trailing_wildcard,
    })
}

/// ASCII case-insensitive `haystack.starts_with(needle)`.
pub(crate) fn starts_with_ci(haystack: &str, needle: &str) -> bool {
    haystack
        .as_bytes()
        .get(..needle.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(needle.as_bytes()))
}

/// ASCII case-insensitive `haystack.ends_with(needle)`.
pub(crate) fn ends_with_ci(haystack: &str, needle: &str) -> bool {
    haystack
        .len()
        .checked_sub(needle.len())
        .and_then(|start| haystack.as_bytes().get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(needle.as_bytes()))
}

/// ASCII case-insensitive `haystack.contains(needle)`; the empty needle is always contained.
pub(crate) fn contains_ci(haystack: &str, needle: &str) -> bool {
    needle.is_empty()
        || haystack
            .as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

fn is_literal(byte: u8) -> bool {
    (0x20..=0x7e).contains(&byte) && !METACHARACTERS.as_bytes().contains(&byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(pattern: &str) -> Option<(bool, &str, bool)> {
        parse(pattern).map(|s| (s.leading_wildcard, s.literal, s.trailing_wildcard))
    }

    #[test]
    fn accepts_the_four_shapes() {
        assert_eq!(shape("abc"), Some((false, "abc", false)));
        assert_eq!(shape(".*abc"), Some((true, "abc", false)));
        assert_eq!(shape("abc.*"), Some((false, "abc", true)));
        assert_eq!(shape(".*abc.*"), Some((true, "abc", true)));
    }

    #[test]
    fn accepts_empty_and_wildcard_only_patterns() {
        assert_eq!(shape(""), Some((false, "", false)));
        assert_eq!(shape(".*"), Some((true, "", false)));
        assert_eq!(shape(".*.*"), Some((true, "", true)));
    }

    #[test]
    fn accepts_punctuation_that_is_not_a_metacharacter() {
        assert_eq!(
            shape("x-y_z /:%=,#&~!@'\"<>;`"),
            Some((false, "x-y_z /:%=,#&~!@'\"<>;`", false))
        );
    }

    #[test]
    fn rejects_every_metacharacter_in_the_literal() {
        for meta in METACHARACTERS.chars() {
            assert_eq!(parse(&format!("a{meta}b")), None, "{meta}");
            assert_eq!(parse(&meta.to_string()), None, "{meta}");
        }
    }

    #[test]
    fn rejects_repeated_wildcards_and_inner_wildcards() {
        for pattern in [".*.*.*", "a.*b", ".+", "a.*.*", "..*", ".*."] {
            assert_eq!(parse(pattern), None, "{pattern}");
        }
    }

    #[test]
    fn rejects_control_and_non_ascii_characters() {
        for pattern in ["a\nb", "\t", "é", "a\u{7f}", "\0"] {
            assert_eq!(parse(pattern), None, "{pattern:?}");
        }
    }

    #[test]
    fn case_insensitive_helpers() {
        assert!(starts_with_ci("Content-Type", "content"));
        assert!(!starts_with_ci("Con", "content"));
        assert!(ends_with_ci("Content-Type", "TYPE"));
        assert!(!ends_with_ci("pe", "type"));
        assert!(contains_ci("X-Session-Id", "session"));
        assert!(!contains_ci("X-Id", "session"));
        assert!(contains_ci("", ""));
        assert!(contains_ci("abc", ""));
        assert!(starts_with_ci("", "") && ends_with_ci("", ""));
    }
}
