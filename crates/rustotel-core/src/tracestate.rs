// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Ports `TraceState` of `opentelemetry/trace/span.py:28-48,234-422` (opentelemetry-python
//! 1.45.3): validation of keys and values, at most 32 members, duplicate rejection and the
//! same warnings (logger `opentelemetry.trace.span`).
//!
//! The Python implementation validates with regular expressions; here the same languages are
//! recognised by hand-written matchers:
//!
//! ```text
//! _KEY_FORMAT   = [a-z][_0-9a-z\-\*\/]{0,255}
//!               | [a-z0-9][_0-9a-z\-\*\/]{0,240}@[a-z][_0-9a-z\-\*\/]{0,13}
//! _VALUE_FORMAT = [\x20-\x2b\x2d-\x3c\x3e-\x7e]{0,255}[\x21-\x2b\x2d-\x3c\x3e-\x7e]
//! ```
//!
//! Warning texts are verbatim from Python, including its typo in "There can't be more 32".

use crate::diag;

const LOGGER: &str = "opentelemetry.trace.span";
const MAX_KEYS: usize = 32;

fn is_key_char(b: u8) -> bool {
    matches!(b, b'_' | b'0'..=b'9' | b'a'..=b'z' | b'-' | b'*' | b'/')
}

/// One side of a key: a first character accepted by `first`, then key characters, at most
/// `max_len` bytes in total.
fn is_key_part(part: &[u8], max_len: usize, first: impl Fn(u8) -> bool) -> bool {
    match part.split_first() {
        Some((&head, tail)) => {
            part.len() <= max_len && first(head) && tail.iter().all(|&c| is_key_char(c))
        }
        None => false,
    }
}

/// `_KEY_PATTERN.fullmatch(key) is not None`.
fn is_valid_key(key: &str) -> bool {
    match key.split_once('@') {
        None => is_key_part(key.as_bytes(), 256, |c| c.is_ascii_lowercase()),
        Some((tenant, system)) => {
            is_key_part(tenant.as_bytes(), 241, |c| {
                c.is_ascii_lowercase() || c.is_ascii_digit()
            }) && is_key_part(system.as_bytes(), 14, |c| c.is_ascii_lowercase())
        }
    }
}

/// `_VALUE_PATTERN.fullmatch(value) is not None`: 1..=256 printable ASCII characters, no
/// `,` and no `=`, last character not a space.
fn is_valid_value(value: &str) -> bool {
    let printable = |c: u8| matches!(c, 0x20..=0x2b | 0x2d..=0x3c | 0x3e..=0x7e);
    (1..=256).contains(&value.len()) && value.bytes().all(printable) && !value.ends_with(' ')
}

/// `_is_valid_pair`.
fn is_valid_pair(key: &str, value: &str) -> bool {
    is_valid_key(key) && is_valid_value(value)
}

fn warn_invalid_pair(key: &str, value: &str) {
    diag::warn(
        LOGGER,
        &format!("Invalid key/value pair ({key}, {value}) found."),
    );
}

/// W3C `tracestate`: an ordered list of at most 32 vendor `key=value` members, immutable like
/// its Python counterpart: [`add`](Self::add), [`update`](Self::update) and
/// [`delete`](Self::delete) return a new state.
///
/// Members are validated on construction; invalid input is dropped with a warning exactly where
/// the SDK drops it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct TraceState {
    entries: Vec<(String, String)>,
}

impl TraceState {
    /// The empty state.
    pub fn new() -> Self {
        TraceState::default()
    }

    /// `TraceState(entries)`: keeps the valid, first-seen members in order and warns about the
    /// others. More than 32 entries: warning and an EMPTY state (like Python, not truncated).
    pub fn from_entries(entries: &[(String, String)]) -> Self {
        let mut state = TraceState::default();
        if entries.len() > MAX_KEYS {
            diag::warn(
                LOGGER,
                &format!("There can't be more than {MAX_KEYS} key/value pairs."),
            );
            return state;
        }
        for (key, value) in entries {
            if !is_valid_pair(key, value) {
                warn_invalid_pair(key, value);
            } else if state.contains(key) {
                diag::warn(LOGGER, &format!("Duplicate key: {key} found."));
            } else {
                state.entries.push((key.clone(), value.clone()));
            }
        }
        state
    }

    /// `TraceState.from_header(header_list)`: one string per `tracestate` header. A malformed
    /// member, a duplicate key or more than 32 members discard everything and yield an empty
    /// state.
    pub fn from_header(header_list: &[&str]) -> Self {
        let members = header_list
            .iter()
            .flat_map(|header| header.split(','))
            .map(|member| member.trim_matches([' ', '\t']))
            .filter(|member| !member.is_empty());
        let mut pairs: Vec<(String, String)> = Vec::new();
        for member in members {
            let Some((key, value)) = parse_member(member) else {
                diag::warn(
                    LOGGER,
                    &format!("Member doesn't match the w3c identifiers format {member}"),
                );
                return TraceState::default();
            };
            if pairs.iter().any(|(k, _)| k == key) {
                return TraceState::default();
            }
            pairs.push((key.to_owned(), value.to_owned()));
        }
        TraceState::from_entries(&pairs)
    }

    /// `to_header()`: `k=v,k=v`, the empty string for an empty state.
    pub fn to_header(&self) -> String {
        let mut out = String::with_capacity(
            self.entries
                .iter()
                .map(|(k, v)| k.len() + v.len() + 2)
                .sum(),
        );
        for (i, (k, v)) in self.entries.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(k);
            out.push('=');
            out.push_str(v);
        }
        out
    }

    /// The value of `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// `key in state`.
    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// The members in header order.
    pub fn iter(&self) -> impl Iterator<Item = &(String, String)> {
        self.entries.iter()
    }

    /// Number of members.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` when there are no members.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `add`: a new state with `key` first. After a warning, a copy of `self` when the pair is
    /// invalid, the state already has 32 members or the key exists.
    pub fn add(&self, key: &str, value: &str) -> TraceState {
        if !is_valid_pair(key, value) {
            warn_invalid_pair(key, value);
            return self.clone();
        }
        if self.len() >= MAX_KEYS {
            diag::warn(LOGGER, "There can't be more 32 key/value pairs.");
            return self.clone();
        }
        if self.contains(key) {
            diag::warn(LOGGER, &format!("The provided key {key} already exists."));
            return self.clone();
        }
        self.with_first(key, value, |_| true)
    }

    /// `update`: an upsert that puts `key` with `value` first (invalid pair: warning and a copy of
    /// `self`). A NEW key on a state that already has 32 members warns and returns a copy of
    /// `self`; an existing key can always be updated.
    pub fn update(&self, key: &str, value: &str) -> TraceState {
        if !is_valid_pair(key, value) {
            warn_invalid_pair(key, value);
            return self.clone();
        }
        if !self.contains(key) && self.len() >= MAX_KEYS {
            diag::warn(LOGGER, "There can't be more 32 key/value pairs.");
            return self.clone();
        }
        self.with_first(key, value, |k| k != key)
    }

    /// `delete`: a new state without `key`; warning and a copy of `self` when it does not
    /// exist.
    pub fn delete(&self, key: &str) -> TraceState {
        if !self.contains(key) {
            diag::warn(LOGGER, &format!("The provided key {key} doesn't exist."));
            return self.clone();
        }
        let entries: Vec<_> = self
            .entries
            .iter()
            .filter(|(k, _)| k != key)
            .cloned()
            .collect();
        TraceState::from_entries(&entries)
    }

    /// `TraceState([(key, value), *kept])` where `kept` are the members whose key passes `keep`.
    fn with_first(&self, key: &str, value: &str, keep: impl Fn(&str) -> bool) -> TraceState {
        let mut entries = Vec::with_capacity(self.len() + 1);
        entries.push((key.to_owned(), value.to_owned()));
        entries.extend(self.entries.iter().filter(|(k, _)| keep(k)).cloned());
        TraceState::from_entries(&entries)
    }
}

/// `_member_pattern.fullmatch(member)`: `(KEY)=(VALUE)`, the member already stripped of blanks.
fn parse_member(member: &str) -> Option<(&str, &str)> {
    let (key, value) = member.split_once('=')?;
    (is_valid_key(key) && is_valid_value(value)).then_some((key, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(p: &[(&str, &str)]) -> Vec<(String, String)> {
        p.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    // ported from opentelemetry-api/tests/trace/test_tracestate.py::TestTraceContextFormat::test_empty_tracestate
    #[test]
    fn test_empty_tracestate() {
        let state = TraceState::new();
        assert_eq!(state.len(), 0);
        assert_eq!(state.to_header(), "");
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_valid_pairs
    #[test]
    fn test_tracestate_valid_pairs() {
        let state =
            TraceState::from_entries(&pairs(&[("1a-2f@foo", "bar1"), ("foo-_*/bar", "bar4")]));
        assert_eq!(state.len(), 2);
        assert!(state.get("foo-_*/bar").is_some());
        assert_eq!(state.get("foo-_*/bar"), Some("bar4"));
        assert_eq!(state.to_header(), "1a-2f@foo=bar1,foo-_*/bar=bar4");
        assert_eq!(state.get("random"), None);
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_add_valid
    #[test]
    fn test_tracestate_add_valid() {
        let new_state = TraceState::new().add("1a-2f@foo", "bar4");
        assert_eq!(new_state.len(), 1);
        assert_eq!(new_state.get("1a-2f@foo"), Some("bar4"));
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_add_invalid
    #[test]
    fn test_tracestate_add_invalid() {
        let new_state = TraceState::new().add("%%%nsasa", "val");
        assert_eq!(new_state.len(), 0);
        let new_state = new_state.add("key", "====val====");
        assert_eq!(new_state.len(), 0);
        assert_eq!(new_state.to_header(), "");
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_update_valid
    #[test]
    fn test_tracestate_update_valid() {
        let state = TraceState::from_entries(&pairs(&[("a", "1")]));
        let new_state = state.update("a", "2");
        assert_eq!(new_state.get("a"), Some("2"));
        let new_state = new_state.add("b", "3");
        assert_ne!(state, new_state);
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_update_invalid
    #[test]
    fn test_tracestate_update_invalid() {
        let state = TraceState::from_entries(&pairs(&[("a", "1")]));
        let new_state = state.update("a", "2=/");
        assert_ne!(new_state.get("a"), Some("2=/"));
        let new_state = new_state.update("a", ",,2,,f");
        assert_ne!(new_state.get("a"), Some(",,2,,f"));
        assert_eq!(new_state.get("a"), Some("1"));
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_update_new_key_added_below_capacity
    #[test]
    fn test_tracestate_update_new_key_added_below_capacity() {
        let small_state = TraceState::from_entries(&pairs(&[("a", "1")]));
        let new_state = small_state.update("b", "2");
        assert_eq!(new_state.get("b"), Some("2"));
        assert_eq!(new_state.get("a"), Some("1"));
    }

    fn full_state() -> TraceState {
        let entries: Vec<(String, String)> = (0..32)
            .map(|i| (format!("key{i}"), format!("value{i}")))
            .collect();
        TraceState::from_entries(&entries)
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_update_at_capacity_new_key_preserved
    #[test]
    fn test_tracestate_update_at_capacity_new_key_preserved() {
        let new_state = full_state().update("newkey", "newvalue");
        assert_eq!(new_state.len(), 32);
        assert_eq!(new_state.get("newkey"), None);
        assert_eq!(new_state.get("key0"), Some("value0"));
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_update_existing_key_at_capacity
    #[test]
    fn test_tracestate_update_existing_key_at_capacity() {
        let new_state = full_state().update("key0", "changed");
        assert_eq!(new_state.len(), 32);
        assert_eq!(new_state.get("key0"), Some("changed"));
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_delete_preserved
    #[test]
    fn test_tracestate_delete_preserved() {
        let state = TraceState::from_entries(&pairs(&[("a", "1"), ("b", "2"), ("c", "3")]));
        let new_state = state.delete("b");
        assert_eq!(new_state.get("b"), None);
        let entries: Vec<_> = new_state.iter().cloned().collect();
        let a_place = entries
            .iter()
            .position(|e| e == &("a".to_string(), "1".to_string()))
            .unwrap();
        let c_place = entries
            .iter()
            .position(|e| e == &("c".to_string(), "3".to_string()))
            .unwrap();
        assert!(a_place <= c_place);
    }

    const ENTRIES: [&str; 4] = [
        "1a-2f@foo=bar1",
        "1a-_*/2b@foo=bar2",
        "foo=bar3",
        "foo-_*/bar=bar4",
    ];

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_from_header
    #[test]
    fn test_tracestate_from_header() {
        let header = ENTRIES.join(",");
        let state = TraceState::from_header(&[&header]);
        assert_eq!(state.to_header(), header);
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_order_changed
    #[test]
    fn test_tracestate_order_changed() {
        let header = ENTRIES.join(",");
        let state = TraceState::from_header(&[&header]);
        let new_state = state.update("foo", "bar33");
        let entries: Vec<_> = new_state.iter().cloned().collect();
        let foo_place = entries
            .iter()
            .position(|e| e == &("foo".to_string(), "bar33".to_string()))
            .unwrap();
        let prev_first_place = entries
            .iter()
            .position(|e| e == &("1a-2f@foo".to_string(), "bar1".to_string()))
            .unwrap();
        assert!(foo_place <= prev_first_place);
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_trace_contains
    #[test]
    fn test_trace_contains() {
        let header = ENTRIES.join(",");
        let state = TraceState::from_header(&[&header]);
        assert!(state.contains("foo"));
        assert!(!state.contains("bar"));
        assert_eq!(state.get("bar"), None);
    }

    // not in upstream: derived from the Python regexes `_KEY_FORMAT` / `_VALUE_FORMAT`
    // (span.py:28-44) and checked against the stock SDK on the same inputs.
    #[test]
    fn key_format_matches_python_regex() {
        for ok in [
            "a",
            "z",
            "a_b-c*d/e",
            "foo-_*/bar",
            "1a-2f@foo",
            "1a-_*/2b@foo",
            "0@a",
            "a@b",
            &format!("a{}", "b".repeat(255)),
            &format!("{}@{}", "1".repeat(241), "b".repeat(14)),
        ] {
            assert!(is_valid_key(ok), "{ok:?} should be valid");
        }
        for bad in [
            "",
            "A",
            "1",
            "_a",
            "-a",
            "a b",
            "a=b",
            "a,b",
            "%%%nsasa",
            "@a",
            "a@",
            "a@1",
            "a@@b",
            "a@b@c",
            "a@B",
            "é",
            &format!("a{}", "b".repeat(256)),
            &format!("{}@b", "1".repeat(242)),
            &format!("a@{}", "b".repeat(15)),
        ] {
            assert!(!is_valid_key(bad), "{bad:?} should be invalid");
        }
    }

    #[test]
    fn value_format_matches_python_regex() {
        for ok in [
            "a",
            "bar1",
            "a b",
            "~",
            "!",
            "x y z",
            &"a".repeat(256),
            &format!("{} b", "a".repeat(253)),
        ] {
            assert!(is_valid_value(ok), "{ok:?} should be valid");
        }
        for bad in [
            "",
            " ",
            "a ",
            "a,b",
            "a=b",
            "====val====",
            "2=/",
            ",,2,,f",
            "a\tb",
            "a\n",
            "é",
            "\u{7f}",
            &"a".repeat(257),
        ] {
            assert!(!is_valid_value(bad), "{bad:?} should be invalid");
        }
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_from_header_optional_whitespace
    #[test]
    fn test_tracestate_from_header_optional_whitespace() {
        let cases: [(&str, &[(&str, &str)]); 6] = [
            ("foo=1 , bar=2", &[("foo", "1"), ("bar", "2")]),
            ("\tfoo=1,\tbar=2\t", &[("foo", "1"), ("bar", "2")]),
            (" foo=1", &[("foo", "1")]),
            ("foo=1,  ,bar=2", &[("foo", "1"), ("bar", "2")]),
            ("foo=1,", &[("foo", "1")]),
            ("foo=a b", &[("foo", "a b")]),
        ];
        for (header, expected) in cases {
            let state = TraceState::from_header(&[header]);
            let got: Vec<(&str, &str)> = state
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            assert_eq!(got, expected, "{header:?}");
        }
    }

    // ported from test_tracestate.py::TestTraceContextFormat::test_tracestate_from_header_long_whitespace_run
    #[test]
    fn test_tracestate_from_header_long_whitespace_run() {
        for whitespace in [" ", "\t"] {
            let header = format!("a=b{}x", whitespace.repeat(100_000));
            let start = std::time::Instant::now();
            let (state, logs) = diag::capture(|| TraceState::from_header(&[&header]));
            assert!(start.elapsed() < std::time::Duration::from_secs(1));
            assert!(state.is_empty());
            assert!(!logs.is_empty());
        }
    }

    #[test]
    fn from_header_strips_every_member_and_each_header_on_its_own() {
        assert_eq!(
            TraceState::from_header(&["a=1 , b=2\t"]).to_header(),
            "a=1,b=2"
        );
        assert_eq!(
            TraceState::from_header(&["a=1,,  ,b=2"]).to_header(),
            "a=1,b=2"
        );
        assert_eq!(TraceState::from_header(&["foo=1", ""]).to_header(), "foo=1");
        assert_eq!(
            TraceState::from_header(&["a=1", " b=2"]).to_header(),
            "a=1,b=2"
        );
        assert_eq!(TraceState::from_header(&["a=b c  "]).to_header(), "a=b c");
        assert!(TraceState::from_header(&["a =1"]).is_empty());
    }

    #[test]
    fn from_header_rejects_everything_on_error() {
        assert!(TraceState::from_header(&["foo=1,bar=2,foo=3"]).is_empty());
        assert!(TraceState::from_header(&["foo=1", "foo=2"]).is_empty());
        assert!(TraceState::from_header(&["foo=1,bar"]).is_empty());
        assert!(TraceState::from_header(&["foo=1,Bar=2"]).is_empty());
        assert!(TraceState::from_header(&["foo=1,bar=2=3"]).is_empty());
        let many: Vec<String> = (0..33).map(|i| format!("k{i}=v")).collect();
        assert!(TraceState::from_header(&[&many.join(",")]).is_empty());
        let max: Vec<String> = (0..32).map(|i| format!("k{i}=v")).collect();
        assert_eq!(TraceState::from_header(&[&max.join(",")]).len(), 32);
    }

    #[test]
    fn constructor_limits_and_duplicates() {
        let many: Vec<(String, String)> = (0..33)
            .map(|i| (format!("k{i}"), "v".to_string()))
            .collect();
        assert!(TraceState::from_entries(&many).is_empty());
        let dup = pairs(&[("a", "1"), ("a", "2"), ("b", "3")]);
        assert_eq!(TraceState::from_entries(&dup).to_header(), "a=1,b=3");
        let bad = pairs(&[("a", "1"), ("B", "2")]);
        assert_eq!(TraceState::from_entries(&bad).to_header(), "a=1");
    }

    #[test]
    fn add_update_delete_edge_cases() {
        let state = TraceState::from_entries(&pairs(&[("a", "1")]));
        assert_eq!(state.add("a", "2"), state, "existing key is rejected");
        assert_eq!(
            state.add("b", "2").to_header(),
            "b=2,a=1",
            "add puts the key first"
        );
        assert_eq!(
            state.update("b", "2").to_header(),
            "b=2,a=1",
            "update with a new key adds it"
        );
        assert_eq!(state.delete("zz"), state);
        let full: Vec<(String, String)> = (0..32)
            .map(|i| (format!("k{i}"), "v".to_string()))
            .collect();
        let full = TraceState::from_entries(&full);
        assert_eq!(full.add("x", "y"), full, "33rd member is rejected");
        assert_eq!(
            full.update("x", "y"),
            full,
            "a new key on a full state is refused"
        );
        assert_eq!(full.update("k5", "w").get("k5"), Some("w"));
        assert!(full.update("k5", "w").to_header().starts_with("k5=w,k0=v"));
    }
}
