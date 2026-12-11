// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Synthetic user-agent detection.

use crate::pattern::contains_ci;

/// `TEST_PATTERNS` of the stock `opentelemetry.util.http.constants`, lower case.
const TEST_PATTERNS: [&str; 1] = ["alwayson"];
/// `BOT_PATTERNS` of the stock `opentelemetry.util.http.constants`, lower case.
const BOT_PATTERNS: [&str; 2] = ["googlebot", "bingbot"];

/// Stock `detect_synthetic_user_agent`: `test` when the lower-cased user agent contains a test
/// pattern, else `bot` when it contains a bot pattern (test wins), else `None`.
///
/// ASCII input is searched case-insensitively without allocating. Other input is lower-cased
/// with the full Unicode mapping first, as `str.lower()` does, because some non-ASCII characters
/// lower-case to ASCII (the Kelvin sign to `k`).
pub fn synthetic_type(user_agent: &str) -> Option<&'static str> {
    if user_agent.is_empty() {
        return None;
    }
    if user_agent.is_ascii() {
        classify(|pattern| contains_ci(user_agent, pattern))
    } else {
        let lower = user_agent.to_lowercase();
        classify(|pattern| lower.contains(pattern))
    }
}

fn classify(contains: impl Fn(&str) -> bool) -> Option<&'static str> {
    if TEST_PATTERNS.iter().any(|pattern| contains(pattern)) {
        Some("test")
    } else if BOT_PATTERNS.iter().any(|pattern| contains(pattern)) {
        Some("bot")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_case_insensitively() {
        assert_eq!(
            synthetic_type("Mozilla/5.0 (compatible; Googlebot/2.1)"),
            Some("bot")
        );
        assert_eq!(synthetic_type("BINGBOT"), Some("bot"));
        assert_eq!(synthetic_type("x AlwaysOn y"), Some("test"));
        assert_eq!(synthetic_type("curl/8.0"), None);
    }

    #[test]
    fn test_wins_over_bot() {
        assert_eq!(synthetic_type("googlebot alwayson"), Some("test"));
        assert_eq!(synthetic_type("alwayson googlebot"), Some("test"));
    }

    #[test]
    fn empty_and_short_inputs() {
        assert_eq!(synthetic_type(""), None);
        assert_eq!(synthetic_type("bot"), None);
    }

    #[test]
    fn non_ascii_input_is_lower_cased_with_unicode_rules() {
        assert_eq!(synthetic_type("ünï alwayson"), Some("test"));
        assert_eq!(synthetic_type("GOOGLEBOT é"), Some("bot"));
        assert_eq!(synthetic_type("bİngbot"), None);
        assert_eq!(synthetic_type("é"), None);
    }
}
