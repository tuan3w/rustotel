// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Ports `opentelemetry/trace/propagation/tracecontext.py` (`TraceContextTextMapPropagator`,
//! opentelemetry-python 1.45.3) as pure functions over header strings; carriers, getters and
//! `Context` handling belong to the bindings.
//!
//! A `traceparent` longer than 512 characters is ignored and the `tracestate` headers are
//! dropped when their combined length exceeds 8192 characters (the fixes for GHSA-mf5v-w3w3-f6cg
//! and GHSA-xcq7-p3pf-p88h; the matchers here are linear and never needed the caps for speed,
//! only for the same accept/reject behaviour).
//!
//! The propagator copies the parsed flags byte as it is (`TraceFlags(int(flags, 16))`):
//! it does not touch the `random-trace-id` flag. `traceparent` therefore round-trips whatever
//! flags the sender used, and the flags of spans created by this SDK (`SAMPLED |
//! RANDOM_TRACE_ID`, see `tracer.rs`) are injected as `03`.

use crate::diag;
use crate::tracestate::TraceState;
use crate::types::{SpanContext, TraceFlags};
use std::sync::Arc;

/// Name of the `traceparent` header.
pub const TRACEPARENT_HEADER_NAME: &str = "traceparent";
/// Name of the `tracestate` header.
pub const TRACESTATE_HEADER_NAME: &str = "tracestate";
/// `TraceContextTextMapPropagator.fields`: the headers [`inject_trace_context`] may produce.
pub const FIELDS: [&str; 2] = [TRACEPARENT_HEADER_NAME, TRACESTATE_HEADER_NAME];

/// Length of `vv-<32 hex>-<16 hex>-ff`.
const TRACEPARENT_LEN: usize = 55;
/// `_TRACEPARENT_MAXIMUM_LENGTH`.
const TRACEPARENT_MAXIMUM_LENGTH: usize = 512;
/// `_TRACECONTEXT_MAXIMUM_TRACESTATE_LENGTH`.
const TRACESTATE_MAXIMUM_LENGTH: usize = 8192;
const LOGGER: &str = "opentelemetry.trace.propagation.tracecontext";

/// `len(s)` of a Python `str`: characters, not bytes.
fn char_len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().count()
    }
}

struct Traceparent {
    version: u8,
    trace_id: u128,
    span_id: u64,
    flags: u8,
    /// `match.group(5)` was non-empty (`-` followed by anything).
    has_residue: bool,
}

/// The value of lowercase hex digits (at most 32 of them); `None` for any other byte.
fn parse_hex(digits: &[u8]) -> Option<u128> {
    digits.iter().try_fold(0u128, |value, &digit| {
        let nibble = match digit {
            b'0'..=b'9' => digit - b'0',
            b'a'..=b'f' => digit - b'a' + 10,
            _ => return None,
        };
        Some((value << 4) | u128::from(nibble))
    })
}

/// `re.search("^[ \t]*([0-9a-f]{2})-([0-9a-f]{32})-([0-9a-f]{16})-([0-9a-f]{2})(?:(-.*)|[ \t]*)$", s)`.
///
/// `.` does not match `\n` and `$` matches at the end or before ONE trailing `\n`; both are
/// reproduced.
fn parse_traceparent(header: &str) -> Option<Traceparent> {
    let s = header.trim_start_matches([' ', '\t']).as_bytes();
    if s.len() < TRACEPARENT_LEN || s[2] != b'-' || s[35] != b'-' || s[52] != b'-' {
        return None;
    }
    let rest = &s[TRACEPARENT_LEN..];
    let has_residue = if let Some(residue) = rest.strip_prefix(b"-") {
        let residue = residue.strip_suffix(b"\n").unwrap_or(residue);
        if residue.contains(&b'\n') {
            return None;
        }
        true
    } else {
        let tail = rest.strip_suffix(b"\n").unwrap_or(rest);
        if !tail.iter().all(|&c| c == b' ' || c == b'\t') {
            return None;
        }
        false
    };
    Some(Traceparent {
        version: u8::try_from(parse_hex(&s[0..2])?).ok()?,
        trace_id: parse_hex(&s[3..35])?,
        span_id: u64::try_from(parse_hex(&s[36..52])?).ok()?,
        flags: u8::try_from(parse_hex(&s[53..55])?).ok()?,
        has_residue,
    })
}

/// `extract`: parses `traceparent` plus every `tracestate` header value into a remote
/// `SpanContext` (`is_remote = true`). `None` when `traceparent` is absent or invalid, with the
/// regex and rules of Python: version `ff`, version `00` with trailing data and all-zero ids
/// are invalid. Only the first `traceparent` header is read (`header[0]`) and it is ignored with a
/// warning beyond 512 characters. The `tracestate` headers are ignored with a warning when
/// `sum(len) + count - 1` exceeds 8192; the span context is still returned.
pub fn extract_trace_context(
    traceparent: Option<&str>,
    tracestate: &[&str],
) -> Option<SpanContext> {
    let traceparent = traceparent?;
    if char_len(traceparent) > TRACEPARENT_MAXIMUM_LENGTH {
        diag::warn(
            LOGGER,
            &format!(
                "traceparent header exceeded the maximum length of {TRACEPARENT_MAXIMUM_LENGTH} characters"
            ),
        );
        return None;
    }
    let parsed = parse_traceparent(traceparent)?;
    let invalid = parsed.trace_id == 0
        || parsed.span_id == 0
        || parsed.version == 0xff
        || (parsed.version == 0x00 && parsed.has_residue);
    if invalid {
        return None;
    }
    let trace_state = if tracestate.iter().map(|h| char_len(h)).sum::<usize>()
        + tracestate.len().saturating_sub(1)
        > TRACESTATE_MAXIMUM_LENGTH
    {
        diag::warn(
            LOGGER,
            &format!(
                "tracestate header exceeded the maximum length of {TRACESTATE_MAXIMUM_LENGTH} characters"
            ),
        );
        TraceState::new()
    } else {
        TraceState::from_header(tracestate)
    };
    Some(SpanContext::new(
        parsed.trace_id,
        parsed.span_id,
        true,
        TraceFlags(parsed.flags),
        Arc::new(trace_state),
    ))
}

/// `inject`: `(traceparent, tracestate)` header values; `tracestate` is `None` when empty.
///
/// Like Python, only a context EQUAL to `INVALID_SPAN_CONTEXT` (zero ids, not remote, default
/// flags, empty state) is skipped (`None`): a context with one valid and one zero id is still
/// injected.
pub fn inject_trace_context(context: &SpanContext) -> Option<(String, Option<String>)> {
    if *context == SpanContext::invalid() {
        return None;
    }
    let traceparent = format!(
        "00-{:032x}-{:016x}-{:02x}",
        context.trace_id, context.span_id, context.trace_flags.0
    );
    let tracestate = (!context.trace_state.is_empty()).then(|| context.trace_state.to_header());
    Some((traceparent, tracestate))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACE_ID: u128 = 0x12345678901234567890123456789012;
    const SPAN_ID: u64 = 0x1234567890123456;
    const TP: &str = "00-12345678901234567890123456789012-1234567890123456-00";

    fn extract(tp: &str, ts: &[&str]) -> Option<SpanContext> {
        extract_trace_context(Some(tp), ts)
    }

    // ported from opentelemetry-api/tests/trace/propagation/test_tracecontexthttptextformat.py::TestTraceContextFormat::test_no_traceparent_header
    #[test]
    fn test_no_traceparent_header() {
        assert!(extract_trace_context(None, &[]).is_none());
        assert!(extract_trace_context(None, &["foo=1"]).is_none());
    }

    // ported from ...::test_headers_with_tracestate
    #[test]
    fn test_headers_with_tracestate() {
        let ctx = extract(TP, &["foo=1,bar=2,baz=3"]).unwrap();
        assert_eq!(ctx.trace_id, TRACE_ID);
        assert_eq!(ctx.span_id, SPAN_ID);
        assert_eq!(ctx.trace_state.get("foo"), Some("1"));
        assert_eq!(ctx.trace_state.get("bar"), Some("2"));
        assert_eq!(ctx.trace_state.get("baz"), Some("3"));
        assert!(ctx.is_remote);
        let (traceparent, tracestate) = inject_trace_context(&ctx).unwrap();
        assert_eq!(traceparent, TP);
        let tracestate = tracestate.unwrap();
        for pair in ["foo=1", "bar=2", "baz=3"] {
            assert!(tracestate.contains(pair));
        }
        assert_eq!(tracestate.matches(',').count(), 2);
    }

    // ported from ...::test_invalid_trace_id
    #[test]
    fn test_invalid_trace_id() {
        assert!(extract(
            "00-00000000000000000000000000000000-1234567890123456-00",
            &["foo=1,bar=2,foo=3"]
        )
        .is_none());
    }

    // ported from ...::test_invalid_parent_id
    #[test]
    fn test_invalid_parent_id() {
        assert!(extract(
            "00-00000000000000000000000000000000-0000000000000000-00",
            &["foo=1,bar=2,foo=3"]
        )
        .is_none());
    }

    // ported from ...::test_no_send_empty_tracestate
    #[test]
    fn test_no_send_empty_tracestate() {
        let ctx = SpanContext::new(
            TRACE_ID,
            SPAN_ID,
            false,
            TraceFlags::DEFAULT,
            Arc::new(TraceState::new()),
        );
        let (traceparent, tracestate) = inject_trace_context(&ctx).unwrap();
        assert!(!traceparent.is_empty());
        assert!(tracestate.is_none());
    }

    // ported from ...::test_format_not_supported
    #[test]
    fn test_format_not_supported() {
        assert!(extract(
            "00-12345678901234567890123456789012-1234567890123456-00-residue",
            &["foo=1,bar=2,foo=3"]
        )
        .is_none());
    }

    // ported from ...::test_propagate_invalid_context
    #[test]
    fn test_propagate_invalid_context() {
        assert!(inject_trace_context(&SpanContext::invalid()).is_none());
    }

    // ported from ...::test_tracestate_empty_header
    #[test]
    fn test_tracestate_empty_header() {
        let ctx = extract(TP, &["foo=1", ""]).unwrap();
        assert_eq!(ctx.trace_state.get("foo"), Some("1"));
    }

    // ported from ...::test_tracestate_header_with_trailing_comma
    #[test]
    fn test_tracestate_header_with_trailing_comma() {
        let ctx = extract(TP, &["foo=1,"]).unwrap();
        assert_eq!(ctx.trace_state.get("foo"), Some("1"));
    }

    // ported from ...::test_tracestate_keys
    #[test]
    fn test_tracestate_keys() {
        let value = [
            "1a-2f@foo=bar1",
            "1a-_*/2b@foo=bar2",
            "foo=bar3",
            "foo-_*/bar=bar4",
        ]
        .join(",");
        let ctx = extract(TP, &[&value]).unwrap();
        assert_eq!(ctx.trace_state.get("1a-2f@foo"), Some("bar1"));
        assert_eq!(ctx.trace_state.get("1a-_*/2b@foo"), Some("bar2"));
        assert_eq!(ctx.trace_state.get("foo"), Some("bar3"));
        assert_eq!(ctx.trace_state.get("foo-_*/bar"), Some("bar4"));
    }

    // ported from ...::test_tracestate_header_exceeds_maximum_length
    #[test]
    fn test_tracestate_header_exceeds_maximum_length() {
        let single = [format!("foo=1{}", " ".repeat(8188))];
        let combined = [
            format!("foo=1{}", " ".repeat(4091)),
            format!("bar=2{}", " ".repeat(4091)),
        ];
        for tracestate in [&single[..], &combined[..]] {
            let headers: Vec<&str> = tracestate.iter().map(String::as_str).collect();
            let (ctx, logs) = diag::capture(|| extract(TP, &headers));
            let ctx = ctx.unwrap();
            assert_eq!(ctx.trace_id, TRACE_ID);
            assert_eq!(ctx.span_id, SPAN_ID);
            assert!(ctx.trace_state.is_empty());
            assert_eq!(logs.len(), 1);
            assert_eq!(
                logs[0].logger,
                "opentelemetry.trace.propagation.tracecontext"
            );
            assert_eq!(
                logs[0].message,
                "tracestate header exceeded the maximum length of 8192 characters"
            );
        }
    }

    // ported from ...::test_tracestate_header_at_maximum_length
    #[test]
    fn test_tracestate_header_at_maximum_length() {
        let single = [format!("foo=1{}", " ".repeat(8187))];
        let combined = [
            format!("foo=1{}", " ".repeat(4090)),
            format!("bar=2{}", " ".repeat(4091)),
        ];
        for tracestate in [&single[..], &combined[..]] {
            let headers: Vec<&str> = tracestate.iter().map(String::as_str).collect();
            let ctx = extract(TP, &headers).unwrap();
            assert_eq!(ctx.trace_state.get("foo"), Some("1"));
        }
    }

    // ported from ...::test_traceparent_header_exceeds_maximum_length
    #[test]
    fn test_traceparent_header_exceeds_maximum_length() {
        let prefix = "01-12345678901234567890123456789012-1234567890123456-00-";
        let traceparent = format!("{prefix}{}", "a".repeat(513 - prefix.len()));
        let (ctx, logs) = diag::capture(|| extract(&traceparent, &[]));
        assert!(ctx.is_none());
        assert_eq!(logs.len(), 1);
        assert_eq!(
            logs[0].message,
            "traceparent header exceeded the maximum length of 512 characters"
        );
    }

    // ported from ...::test_traceparent_header_at_maximum_length
    #[test]
    fn test_traceparent_header_at_maximum_length() {
        let prefix = "01-12345678901234567890123456789012-1234567890123456-00-";
        let traceparent = format!("{prefix}{}", "a".repeat(512 - prefix.len()));
        let ctx = extract(&traceparent, &[]).unwrap();
        assert_eq!(ctx.trace_id, TRACE_ID);
        assert_eq!(ctx.span_id, SPAN_ID);
    }

    // ported from ...::test_traceparent_whitespace_and_suffix
    #[test]
    fn test_traceparent_whitespace_and_suffix() {
        let base = "-12345678901234567890123456789012-1234567890123456-01";
        let cases = [
            (format!("00{base}"), true),
            (format!("00{base} \t "), true),
            (format!("00{base}-x"), false),
            (format!("00{base}-{}", " ".repeat(100)), false),
            (format!("01{base}-x"), true),
            (format!("01{base}-{}", " ".repeat(100)), true),
            (format!("01{base} -x"), false),
            (format!("01{base}-{}\nx", " ".repeat(100)), false),
        ];
        for (traceparent, valid) in cases {
            let ctx = extract(&traceparent, &[]);
            assert_eq!(ctx.is_some(), valid, "{traceparent:?}");
            if let Some(ctx) = ctx {
                assert_eq!(ctx.trace_id, TRACE_ID);
                assert_eq!(ctx.span_id, SPAN_ID);
                assert_eq!(ctx.trace_flags, TraceFlags::SAMPLED);
            }
        }
    }

    #[test]
    fn the_caps_count_characters_not_bytes() {
        let prefix = "01-12345678901234567890123456789012-1234567890123456-00-";
        let at_cap = format!("{prefix}{}", "é".repeat(512 - prefix.len()));
        assert!(at_cap.len() > 512);
        assert!(extract(&at_cap, &[]).is_some());
        let over = format!("{prefix}{}", "é".repeat(513 - prefix.len()));
        assert!(extract(&over, &[]).is_none());
    }

    // ported from ...::test_fields (the injected header names are exactly `fields`)
    #[test]
    fn test_fields() {
        let state = TraceState::from_entries(&[("a".to_string(), "b".to_string())]);
        let ctx = SpanContext::new(1, 2, false, TraceFlags(3), Arc::new(state));
        let (traceparent, tracestate) = inject_trace_context(&ctx).unwrap();
        assert_eq!(
            traceparent,
            "00-00000000000000000000000000000001-0000000000000002-03"
        );
        assert_eq!(tracestate.as_deref(), Some("a=b"));
        assert_eq!(FIELDS, ["traceparent", "tracestate"]);
    }

    // ported from ...::test_extract_no_trace_parent_to_explicit_ctx / _to_implicit_ctx (the
    // "context is left unchanged" case is `None` here: the bindings keep the context)
    #[test]
    fn test_extract_no_trace_parent_to_ctx() {
        assert!(extract_trace_context(None, &["foo=1"]).is_none());
    }

    // ported from ...::test_extract_invalid_trace_parent_to_explicit_ctx / _to_implicit_ctx
    #[test]
    fn test_extract_invalid_trace_parent_to_ctx() {
        for tp in [
            "invalid",
            "00-00000000000000000000000000000000-1234567890123456-00",
            "00-12345678901234567890123456789012-0000000000000000-00",
            "00-12345678901234567890123456789012-1234567890123456-00-residue",
        ] {
            assert!(extract(tp, &["foo=1"]).is_none(), "{tp}");
        }
    }

    // not in upstream: regex corner cases of `_TRACEPARENT_HEADER_FORMAT` (checked against
    // `re.search` of 1.45.3 on the same inputs)
    #[test]
    fn traceparent_regex_corner_cases() {
        let ok = |s: &str| extract(s, &[]).is_some();
        assert!(ok(TP));
        assert!(
            ok(&format!("  \t{TP} \t")),
            "leading/trailing blanks are allowed"
        );
        assert!(
            ok(&format!("{TP}\n")),
            "`$` matches before a trailing newline"
        );
        assert!(ok(&format!("{TP} \n")));
        assert!(!ok(&format!("{TP}\n\n")));
        assert!(!ok(&format!("{TP}x")));
        assert!(
            !ok(&format!("{TP}-")),
            "version 00 with group 5 (even just `-`)"
        );
        assert!(!ok(&format!("{TP}-x")));
        assert!(ok(
            "01-12345678901234567890123456789012-1234567890123456-01-extra-fields"
        ));
        assert!(ok(
            "01-12345678901234567890123456789012-1234567890123456-01-extra\n"
        ));
        assert!(
            !ok("01-12345678901234567890123456789012-1234567890123456-01-ex\ntra"),
            "`.` does not match newline"
        );
        assert!(ok(
            "01-12345678901234567890123456789012-1234567890123456-01"
        ));
        assert!(!ok(
            "01-12345678901234567890123456789012-1234567890123456-01x"
        ));
        assert!(!ok(
            "ff-12345678901234567890123456789012-1234567890123456-01"
        ));
        assert!(
            !ok("FF-12345678901234567890123456789012-1234567890123456-01"),
            "uppercase hex"
        );
        assert!(!ok(
            "00-1234567890123456789012345678901-1234567890123456-01"
        ));
        assert!(!ok(
            "00-123456789012345678901234567890123-1234567890123456-01"
        ));
        assert!(!ok(
            "00_12345678901234567890123456789012-1234567890123456-01"
        ));
        assert!(!ok(
            "00-12345678901234567890123456789012-1234567890123456-0"
        ));
        assert!(!ok(""));
        assert!(!ok(
            "é0-12345678901234567890123456789012-1234567890123456-01"
        ));
    }

    #[test]
    fn flags_are_copied_verbatim() {
        let ctx = extract(
            "00-12345678901234567890123456789012-1234567890123456-03",
            &[],
        )
        .unwrap();
        assert_eq!(ctx.trace_flags, TraceFlags(3));
        assert!(ctx.trace_flags.sampled() && ctx.trace_flags.random_trace_id());
        let ctx = extract(
            "00-12345678901234567890123456789012-1234567890123456-ff",
            &[],
        )
        .unwrap();
        assert_eq!(ctx.trace_flags.0, 0xff);
        assert!(inject_trace_context(&ctx).unwrap().0.ends_with("-ff"));
    }

    #[test]
    fn inject_only_skips_the_invalid_constant() {
        let half = SpanContext::new(
            0,
            SPAN_ID,
            false,
            TraceFlags::DEFAULT,
            Arc::new(TraceState::new()),
        );
        assert!(!half.is_valid());
        assert!(
            inject_trace_context(&half).is_some(),
            "python compares to INVALID_SPAN_CONTEXT, not is_valid"
        );
        let flagged = SpanContext::new(
            0,
            0,
            false,
            TraceFlags::SAMPLED,
            Arc::new(TraceState::new()),
        );
        assert!(inject_trace_context(&flagged).is_some());
        let remote = SpanContext::new(0, 0, true, TraceFlags::DEFAULT, Arc::new(TraceState::new()));
        assert!(inject_trace_context(&remote).is_some());
    }
}
