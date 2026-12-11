// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Query string redaction: `redact_query_string` of the stock `opentelemetry.util.http`, and the
//! decision whether stock `redact_url` can change a URL.

use std::borrow::Cow;

use crate::pystr::unquote;

/// `PARAMS_TO_REDACT` of the stock `opentelemetry.util.http`.
const PARAMS_TO_REDACT: [&str; 7] = [
    "AWSAccessKeyId",
    "Signature",
    "sig",
    "X-Goog-Signature",
    "X-Amz-Signature",
    "X-Amz-Credential",
    "X-Amz-Security-Token",
];

/// Stock `redact_query_string`: the value of every `name=value` field whose percent-decoded name
/// is in `PARAMS_TO_REDACT` becomes `REDACTED`; the name is kept as sent and every other field
/// is kept byte for byte. The match is case sensitive. A field without `=` has no value to
/// redact. A query that holds nothing to redact is returned borrowed.
pub fn redact_query_string(query: &str) -> Cow<'_, str> {
    let mut redacted: Option<String> = None;
    let mut copied = 0;
    let mut start = 0;
    for field in query.split('&') {
        let end = start + field.len();
        let sensitive = field.split_once('=').filter(|(name, _)| is_sensitive(name));
        if let Some((name, _)) = sensitive {
            let out = redacted.get_or_insert_with(|| String::with_capacity(query.len()));
            let value_start = start + name.len() + 1;
            out.push_str(&query[copied..value_start]);
            out.push_str("REDACTED");
            copied = end;
        }
        start = end + 1;
    }
    match redacted {
        Some(mut out) => {
            out.push_str(&query[copied..]);
            Cow::Owned(out)
        }
        None => Cow::Borrowed(query),
    }
}

fn is_sensitive(name: &str) -> bool {
    let name = unquote(name);
    PARAMS_TO_REDACT.contains(&name.as_ref())
}

/// Whether stock `redact_url(url)` might return something other than `url`.
///
/// Conservative: `false` proves `redact_url(url) == url`, so the caller may skip Python;
/// `true` only means Python must decide. The proof, per stock stage:
///
/// * `remove_url_credentials` rewrites a URL only when `urlparse` finds a scheme and a netloc
///   and the netloc contains `@`. `urlsplit` finds a netloc only when the text right after the
///   first `:` starts with `//`, that first `:` being the one of the first `://`; the netloc ends
///   at the first of `/ ? #`. A URL without `@` in that span is therefore never rewritten.
/// * `redact_query_parameters` rewrites a URL only when `parse_qs(query)` has a key equal to a
///   name in `PARAMS_TO_REDACT`. `urlsplit` takes the query after the first `?`, so it is a part
///   of the text after the first `?`. A key is the `unquote_plus` of a raw field name; without
///   `%` that is the raw text with `+` turned into a space, and no redacted name contains a
///   space, so such a key equals a redacted name only if the raw text contains it. No `%` and no
///   redacted name as a substring therefore means no rewrite.
/// * `urlsplit` deletes `\t`, `\r` and `\n` before parsing, which could assemble a delimiter or a
///   parameter name out of text this scan does not see as one; any of them answers `true`.
///
/// `ValueError`s raised by `urlparse` are swallowed by the stock code and return the URL as is,
/// which never contradicts a `false` answer.
pub fn needs_python_redaction(url: &str) -> bool {
    url.contains(['\t', '\r', '\n']) || has_userinfo(url) || query_may_hold_secret(url)
}

fn has_userinfo(url: &str) -> bool {
    let Some((_, after_scheme)) = url.split_once("://") else {
        return false;
    };
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    after_scheme[..authority_end].contains('@')
}

fn query_may_hold_secret(url: &str) -> bool {
    url.split_once('?').is_some_and(|(_, query)| {
        query.contains('%') || PARAMS_TO_REDACT.iter().any(|name| query.contains(name))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sensitive_value_is_redacted_and_the_rest_kept_verbatim() {
        for name in PARAMS_TO_REDACT {
            assert_eq!(
                redact_query_string(&format!("b=1%20x&{name}=secret&c=%2Ffoo")),
                format!("b=1%20x&{name}=REDACTED&c=%2Ffoo")
            );
        }
        assert_eq!(
            redact_query_string("Signature=one&Signature=two"),
            "Signature=REDACTED&Signature=REDACTED"
        );
        assert_eq!(
            redact_query_string("Signature=a=b&x"),
            "Signature=REDACTED&x"
        );
    }

    #[test]
    fn an_encoded_name_is_matched_decoded_and_reported_as_sent() {
        assert_eq!(
            redact_query_string("color=blue&%53%69gnature=secret"),
            "color=blue&%53%69gnature=REDACTED"
        );
        assert_eq!(
            redact_query_string("Signature=a%26x%3D1&k=v"),
            "Signature=REDACTED&k=v"
        );
    }

    #[test]
    fn nothing_to_redact_is_borrowed() {
        for query in [
            "",
            "&",
            "a=1&b",
            "Signature",
            "SIGNATURE=x",
            "Signature%3Dx",
            "foo?Signature=x",
            "sigx=1",
        ] {
            let redacted = redact_query_string(query);
            assert!(matches!(redacted, Cow::Borrowed(_)), "{query}");
            assert_eq!(redacted, query);
        }
    }

    #[test]
    fn plain_urls_need_no_python() {
        for url in [
            "",
            "http://host",
            "http://host:8080/a/b?x=1&y=2",
            "https://h/p#frag@x",
            "https://h/p?q=a@b",
            "/relative/path?x=1",
            "mailto:a@b.c",
            "http://h/a?Sign=1&SIGNATURE=2&AWSAccessKey=3",
        ] {
            assert!(!needs_python_redaction(url), "{url}");
        }
    }

    #[test]
    fn userinfo_in_the_authority_needs_python() {
        for url in [
            "http://user@host",
            "http://user:pw@host/p",
            "http://h@/p",
            "ftp://@",
            "x://@",
        ] {
            assert!(needs_python_redaction(url), "{url}");
        }
    }

    #[test]
    fn at_sign_after_the_authority_is_harmless() {
        for url in ["http://host/a@b", "http://host?x@y", "http://host#a@b"] {
            assert!(!needs_python_redaction(url), "{url}");
        }
    }

    #[test]
    fn secret_parameter_names_need_python() {
        for name in PARAMS_TO_REDACT {
            assert!(
                needs_python_redaction(&format!("http://h/p?{name}=v")),
                "{name}"
            );
            assert!(
                needs_python_redaction(&format!("http://h/p?a=1&x{name}y=v")),
                "{name}"
            );
        }
        assert!(!needs_python_redaction("http://h/Signature?x=1"));
        assert!(!needs_python_redaction("http://h/p#Signature=1"));
    }

    #[test]
    fn percent_in_the_query_needs_python() {
        assert!(needs_python_redaction("http://h/p?%53ignature=v"));
        assert!(!needs_python_redaction("http://h/p%20q"));
    }

    #[test]
    fn deleted_control_characters_need_python() {
        for url in ["http://h/p?Sig\nnature=v", "http:/\n/u@h", "a\tb", "x\r"] {
            assert!(needs_python_redaction(url), "{url:?}");
        }
    }
}
