// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Python `str` semantics that differ from Rust's: `str.strip()` and `urllib.parse.unquote`.

use std::borrow::Cow;

/// Mirrors `str.isspace` for one character.
///
/// Python's whitespace set is Unicode `White_Space` plus the four ASCII separators
/// `U+001C..=U+001F`, which Rust's [`char::is_whitespace`] does not include.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

/// Mirrors `str.strip()` without arguments.
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// [`strip`] on a possibly owned string; borrowed input stays borrowed, owned input is only
/// reallocated when something is actually stripped.
pub fn strip_cow(text: Cow<'_, str>) -> Cow<'_, str> {
    match text {
        Cow::Borrowed(text) => Cow::Borrowed(strip(text)),
        Cow::Owned(text) => {
            let stripped = strip(&text);
            if stripped.len() == text.len() {
                Cow::Owned(text)
            } else {
                Cow::Owned(stripped.to_owned())
            }
        }
    }
}

/// Mirrors `urllib.parse.unquote(text)` with its default `encoding="utf-8", errors="replace"`.
///
/// Each valid `%XX` becomes its byte, an invalid `%` stays literal, and the resulting bytes are
/// decoded as UTF-8 with invalid sequences replaced by U+FFFD. Stock Python decodes each maximal
/// ASCII run separately; decoding the whole buffer once gives the same text, because every
/// non-ASCII character starts with a lead byte that terminates any incomplete sequence before it.
/// Text without `%` is returned as is.
pub fn unquote(text: &str) -> Cow<'_, str> {
    if !text.contains('%') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        let escaped = match (byte, bytes.get(i + 1), bytes.get(i + 2)) {
            (b'%', Some(&hi), Some(&lo)) => hex_pair(hi, lo),
            _ => None,
        };
        if let Some(value) = escaped {
            decoded.push(value);
            i += 3;
        } else {
            decoded.push(byte);
            i += 1;
        }
    }
    Cow::Owned(match String::from_utf8(decoded) {
        Ok(text) => text,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    })
}

fn hex_pair(hi: u8, lo: u8) -> Option<u8> {
    let hi = char::from(hi).to_digit(16)?;
    let lo = char::from(lo).to_digit(16)?;
    u8::try_from(hi << 4 | lo).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_set_is_pythons() {
        let spaces: Vec<char> = (0..=0x20_000u32)
            .filter_map(char::from_u32)
            .filter(|&c| is_space(c))
            .collect();
        let expected = "\t\n\u{b}\u{c}\r\u{1c}\u{1d}\u{1e}\u{1f} \u{85}\u{a0}\u{1680}\
             \u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\
             \u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}";
        assert_eq!(spaces, expected.chars().collect::<Vec<_>>());
    }

    #[test]
    fn strip_removes_separators_both_sides() {
        assert_eq!(strip("\u{1c} a b \u{3000}"), "a b");
        assert_eq!(strip(""), "");
        assert_eq!(strip("  \t"), "");
    }

    #[test]
    fn strip_cow_keeps_borrow_and_reuses_owned() {
        assert!(matches!(
            strip_cow(Cow::Borrowed(" a ")),
            Cow::Borrowed("a")
        ));
        let owned = strip_cow(Cow::Owned("ab".to_owned()));
        assert!(matches!(&owned, Cow::Owned(text) if text == "ab"));
        assert_eq!(strip_cow(Cow::Owned(" ab ".to_owned())), "ab");
    }

    #[test]
    fn unquote_without_percent_borrows() {
        assert!(matches!(unquote("plain+text"), Cow::Borrowed("plain+text")));
    }

    #[test]
    fn unquote_decodes_valid_escapes_only() {
        assert_eq!(unquote("a%20b%2Fc%2fd"), "a b/c/d");
        assert_eq!(unquote("100%"), "100%");
        assert_eq!(unquote("%4"), "%4");
        assert_eq!(unquote("%zz%4g%g4"), "%zz%4g%g4");
        assert_eq!(unquote("%%41"), "%A");
        assert_eq!(unquote("a+b"), "a+b");
    }

    #[test]
    fn unquote_decodes_utf8_and_replaces_invalid_bytes() {
        assert_eq!(unquote("%C3%A9"), "é");
        assert_eq!(unquote("%E2%82"), "\u{fffd}");
        assert_eq!(unquote("%F0%80%80"), "\u{fffd}\u{fffd}\u{fffd}");
        assert_eq!(unquote("%ED%A0%80"), "\u{fffd}\u{fffd}\u{fffd}");
        assert_eq!(unquote("%C3é"), "\u{fffd}é");
        assert_eq!(unquote("é%A9"), "é\u{fffd}");
        assert_eq!(unquote("é%C3%A9"), "éé");
    }
}
