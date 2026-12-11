// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Environment access shared by every module that reads `OTEL_*` variables.
//!
//! Readers take an [`EnvLookup`] instead of calling `std::env` directly, so tests inject a
//! fixed environment and never touch (or race on) the process-global one.

/// Looks an environment variable up by name; `None` when it is not set.
pub type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The process environment. A value that is not valid Unicode is converted lossily, like
/// Python's `os.environ` does with surrogate escapes.
pub(crate) fn process_env(name: &str) -> Option<String> {
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
}

/// Python `str.strip()`: Unicode whitespace plus the ASCII separators U+001C..U+001F, which
/// Python's `str.isspace` accepts and Rust's `char::is_whitespace` does not.
pub(crate) fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// `int(text)` of Python for the forms an environment variable can have: surrounding
/// whitespace, an optional sign, ASCII digits with single underscores between digits.
/// Out-of-range values saturate (Python ints are unbounded; the later validation only looks
/// at the sign and at the order of the values).
pub(crate) fn py_int(text: &str) -> Option<i64> {
    let text = py_strip(text);
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let mut value: i64 = 0;
    for digit in digits.bytes().filter(|&b| b != b'_') {
        if !digit.is_ascii_digit() {
            return None;
        }
        value = value
            .saturating_mul(10)
            .saturating_add(i64::from(digit - b'0'));
    }
    Some(if negative { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn py_int_strips_like_python() {
        assert_eq!(py_int(" \u{1c}5\u{1f} "), Some(5));
        assert_eq!(py_int("\t-7\n"), Some(-7));
        assert_eq!(py_int("+1_0"), Some(10));
        assert_eq!(py_int("1__0"), None);
        assert_eq!(py_int("0x10"), None);
        assert_eq!(py_int("-99999999999999999999999"), Some(-i64::MAX));
    }
}
