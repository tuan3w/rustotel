// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Response status handling and Python-compatible integer parsing.

use std::borrow::Cow;

use crate::attrs::Attributes;
use crate::semconv::{key, StabilityMode};

/// The status of a response as stock `set_status_code` sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpStatus<'a> {
    /// `int(status)` succeeded.
    Code(i64),
    /// `int(status)` raised `ValueError`: the stock code continues with -1 and keeps this
    /// `str(status)` text for the attributes and the status description.
    Invalid(&'a str),
}

/// The span status the stock code sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanStatusKind {
    /// `StatusCode.UNSET`.
    Unset,
    /// `StatusCode.ERROR`.
    Error,
}

/// What stock `set_status_code(span, status, metrics, mode)` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusOutcome<'a> {
    /// The attributes stock `_set_status` sets on the span and, identically and in the same
    /// order, stores in the metric attributes dict.
    pub attrs: Attributes<'a>,
    /// The span status.
    pub status: SpanStatusKind,
    /// The status description; only the non-integer path has one.
    pub description: Option<String>,
}

/// Stock `set_status_code` for a server span (`_set_status(server_span=True)`).
///
/// A negative code, which is what an unparsable status becomes, sets `error.type` (new
/// convention only) and an error status described as `Non-integer HTTP status: <text>`. Any
/// other code sets `http.status_code` (old) and `http.response.status_code` (new), and, when the
/// new convention is reported and `http_status_to_status_code` says error, `error.type`. The
/// attribute text is `str(status)`, which for a code is its decimal form.
pub fn server_status(status: HttpStatus<'_>, mode: StabilityMode) -> StatusOutcome<'_> {
    let (code, text) = match status {
        HttpStatus::Code(code) => (code, None),
        HttpStatus::Invalid(text) => (-1, Some(text)),
    };
    let status_text = || text.map_or_else(|| Cow::Owned(code.to_string()), Cow::Borrowed);
    let mut attrs = Attributes::with_capacity(3);
    if code < 0 {
        let status_text = status_text();
        let description = format!("Non-integer HTTP status: {status_text}");
        if mode.report_new() {
            attrs.push(key::ERROR_TYPE, status_text);
        }
        return StatusOutcome {
            attrs,
            status: SpanStatusKind::Error,
            description: Some(description),
        };
    }
    let kind = http_status_to_status_code(code);
    if mode.report_old() {
        attrs.push(key::HTTP_STATUS_CODE, code);
    }
    if mode.report_new() {
        attrs.push(key::HTTP_RESPONSE_STATUS_CODE, code);
        if kind == SpanStatusKind::Error {
            attrs.push(key::ERROR_TYPE, status_text());
        }
    }
    StatusOutcome {
        attrs,
        status: kind,
        description: None,
    }
}

/// Stock `http_status_to_status_code(status, server_span=True)` with `allow_redirect=True`:
/// codes below 100 and above 499 are errors, the 4xx range is not for a server span.
fn http_status_to_status_code(code: i64) -> SpanStatusKind {
    if (100..=499).contains(&code) {
        SpanStatusKind::Unset
    } else {
        SpanStatusKind::Error
    }
}

/// What stock `int(text)` does to a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PythonInt {
    /// `int(text)` succeeded and fits an `i64`.
    Value(i64),
    /// `int(text)` raises `ValueError`.
    NotAnInteger,
    /// The answer depends on what Python knows: the text is non-ASCII (Unicode digits and
    /// spaces are accepted) or the value does not fit an `i64`. The caller asks Python.
    NeedsPython,
}

/// Stock `int(text)` for the `content-length` header.
///
/// ASCII input only: Python strips the C `isspace` characters (not the wider `str.isspace` set,
/// so `\x1c`..`\x1f` are rejected), accepts one optional sign and base-10 digits with single `_` separators strictly between digits, and rejects everything
/// else. Leading zeros are fine. Anything non-ASCII or beyond `i64` is [`PythonInt::NeedsPython`].
pub fn int_from_python_str(text: &str) -> PythonInt {
    if !text.is_ascii() {
        return PythonInt::NeedsPython;
    }
    let trimmed = text.trim_matches(is_c_space);
    let (negative, digits) = match trimmed.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    match parse_digits(digits.as_bytes()) {
        Digits::Malformed => PythonInt::NotAnInteger,
        Digits::TooBig => PythonInt::NeedsPython,
        Digits::Value(magnitude) => {
            let signed = if negative { -magnitude } else { magnitude };
            i64::try_from(signed).map_or(PythonInt::NeedsPython, PythonInt::Value)
        }
    }
}

/// The characters C's `isspace` accepts in the C locale, which is what `int()` strips from ASCII
/// text.
fn is_c_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// The outcome of reading the unsigned part of a Python integer literal.
enum Digits {
    /// Not a valid decimal literal body: `int()` raises `ValueError`, whatever the size.
    Malformed,
    /// Valid, but the magnitude overflows 128 bits, far beyond any `i64`.
    TooBig,
    /// Valid, with this magnitude.
    Value(i128),
}

fn parse_digits(digits: &[u8]) -> Digits {
    let mut value = Some(0_i128);
    let mut previous_digit = false;
    for &byte in digits {
        match byte {
            b'0'..=b'9' => {
                let digit = i128::from(byte - b'0');
                value = value.and_then(|v| v.checked_mul(10)?.checked_add(digit));
                previous_digit = true;
            }
            b'_' if previous_digit => previous_digit = false,
            _ => return Digits::Malformed,
        }
    }
    match (previous_digit, value) {
        (false, _) => Digits::Malformed,
        (true, Some(value)) => Digits::Value(value),
        (true, None) => Digits::TooBig,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use StabilityMode::{Default, Http, HttpDup};

    fn flat(outcome: &StatusOutcome<'_>) -> Vec<(&'static str, String)> {
        outcome
            .attrs
            .iter()
            .map(|(k, v)| {
                let text = v
                    .as_str()
                    .map_or_else(|| format!("#{}", v.as_int().unwrap_or(0)), str::to_owned);
                (*k, text)
            })
            .collect()
    }

    #[test]
    fn mapping_boundaries() {
        for (code, error) in [
            (0, true),
            (99, true),
            (100, false),
            (299, false),
            (300, false),
            (399, false),
            (400, false),
            (404, false),
            (499, false),
            (500, true),
            (600, true),
            (i64::MAX, true),
        ] {
            let outcome = server_status(HttpStatus::Code(code), Default);
            let expected = if error {
                SpanStatusKind::Error
            } else {
                SpanStatusKind::Unset
            };
            assert_eq!(outcome.status, expected, "{code}");
            assert_eq!(outcome.description, None);
        }
    }

    #[test]
    fn old_mode_sets_the_old_status_code_only() {
        let outcome = server_status(HttpStatus::Code(500), Default);
        assert_eq!(flat(&outcome), [(key::HTTP_STATUS_CODE, "#500".to_owned())]);
    }

    #[test]
    fn new_mode_adds_error_type_for_errors_only() {
        let ok = server_status(HttpStatus::Code(404), Http);
        assert_eq!(
            flat(&ok),
            [(key::HTTP_RESPONSE_STATUS_CODE, "#404".to_owned())]
        );
        let err = server_status(HttpStatus::Code(503), Http);
        assert_eq!(
            flat(&err),
            [
                (key::HTTP_RESPONSE_STATUS_CODE, "#503".to_owned()),
                (key::ERROR_TYPE, "503".to_owned()),
            ]
        );
    }

    #[test]
    fn dup_mode_keeps_old_then_new_order() {
        let err = server_status(HttpStatus::Code(99), HttpDup);
        assert_eq!(
            flat(&err),
            [
                (key::HTTP_STATUS_CODE, "#99".to_owned()),
                (key::HTTP_RESPONSE_STATUS_CODE, "#99".to_owned()),
                (key::ERROR_TYPE, "99".to_owned()),
            ]
        );
    }

    #[test]
    fn invalid_status_is_an_error_with_a_description() {
        let outcome = server_status(HttpStatus::Invalid("abc"), Http);
        assert_eq!(flat(&outcome), [(key::ERROR_TYPE, "abc".to_owned())]);
        assert_eq!(outcome.status, SpanStatusKind::Error);
        assert_eq!(
            outcome.description.as_deref(),
            Some("Non-integer HTTP status: abc")
        );
        assert!(matches!(outcome.attrs.get(key::ERROR_TYPE), Some(v) if v.as_str() == Some("abc")));
        let old = server_status(HttpStatus::Invalid("abc"), Default);
        assert!(old.attrs.is_empty());
        assert_eq!(
            old.description.as_deref(),
            Some("Non-integer HTTP status: abc")
        );
        assert_eq!(
            server_status(HttpStatus::Invalid(""), HttpDup).attrs.len(),
            1
        );
    }

    #[test]
    fn negative_codes_take_the_non_integer_path_with_their_decimal_text() {
        let outcome = server_status(HttpStatus::Code(-7), HttpDup);
        assert_eq!(flat(&outcome), [(key::ERROR_TYPE, "-7".to_owned())]);
        assert_eq!(
            outcome.description.as_deref(),
            Some("Non-integer HTTP status: -7")
        );
        assert_eq!(outcome.status, SpanStatusKind::Error);
    }

    #[test]
    fn int_accepts_what_python_accepts() {
        let cases = [
            ("0", 0),
            ("42", 42),
            (" 42\t", 42),
            ("\x0b42\x0c", 42),
            ("\r\n42 \t", 42),
            ("+42", 42),
            ("-42", -42),
            ("-0", 0),
            ("007", 7),
            ("1_000", 1000),
            ("0_7", 7),
            ("1_0_0", 100),
            ("9223372036854775807", i64::MAX),
            ("-9223372036854775808", i64::MIN),
            ("0000000000000000000000000000000000001", 1),
        ];
        for (text, value) in cases {
            assert_eq!(
                int_from_python_str(text),
                PythonInt::Value(value),
                "{text:?}"
            );
        }
    }

    #[test]
    fn int_rejects_what_python_rejects() {
        for text in [
            "", " ", "+", "-", "--1", "+-1", "1__0", "_1", "1_", "1_ ", "- 1", "1 2", "0x10",
            "1e3", "1.0", "abc", "12a", "\u{1c}42", "42\u{1f}", "\u{0}1", "1\u{0}", "1\n2",
        ] {
            assert_eq!(
                int_from_python_str(text),
                PythonInt::NotAnInteger,
                "{text:?}"
            );
        }
    }

    #[test]
    fn int_defers_non_ascii_and_big_values_to_python() {
        for text in [
            "١٢٣",
            "1\u{a0}",
            "９",
            "9223372036854775808",
            "-9223372036854775809",
            "18446744073709551616",
            "99999999999999999999999999999999999999999999",
        ] {
            assert_eq!(
                int_from_python_str(text),
                PythonInt::NeedsPython,
                "{text:?}"
            );
        }
    }

    #[test]
    fn big_values_followed_by_garbage_are_not_integers() {
        assert_eq!(
            int_from_python_str("99999999999999999999999999999999999999999999x"),
            PythonInt::NotAnInteger
        );
    }
}
