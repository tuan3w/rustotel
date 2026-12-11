// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Bounded attribute maps and lists.
//!
//! Ports `opentelemetry/attributes/__init__.py` (`_clean_attribute_value`, `BoundedAttributes`)
//! and `sdk/util/__init__.py` (`BoundedList`) of opentelemetry-python 1.45.3. Semantics worth
//! knowing: every value is cleaned recursively, never rejected: `None`, `bytes`, mappings and
//! heterogeneous or nested sequences are kept, an object outside the attribute types becomes
//! its `str()` (or `None`) with a warning; setting an existing key deletes it and re-inserts it
//! at the END; when full the OLDEST entry is evicted with a warning and `dropped` incremented
//! (the new value is still stored); `maxlen == Some(0)` drops everything before any
//! validation; strings at any depth are truncated to `max_value_len` characters, with a warning.

use crate::diag;
use crate::value::Value;
use std::collections::VecDeque;
use std::fmt;

const LOGGER: &str = "opentelemetry.attributes";

/// `value[:max_len]` on a `str`: truncation by characters (code points), not bytes.
fn truncate_chars(mut s: String, max_len: Option<usize>) -> String {
    if let Some(max) = max_len {
        // `chars().count() <= len()`: a string no longer than `max` bytes cannot need truncation
        if s.len() > max {
            if let Some((idx, _)) = s.char_indices().nth(max) {
                diag::warn(
                    LOGGER,
                    &format!("String attribute value exceeds max length of {max}, truncating."),
                );
                s.truncate(idx);
            }
        }
    }
    s
}

/// `_clean_attribute_value`: the recursively cleaned value. Sequences keep their elements,
/// mappings drop entries with an empty key, strings are truncated to `max_len` characters and an
/// [`Value::Unsupported`] object is replaced by its text (or `Null`), each with the SDK's warning.
pub(crate) fn clean_value(value: Value, max_len: Option<usize>) -> Value {
    match value {
        Value::Null
        | Value::Bool(_)
        | Value::Int(_)
        | Value::BigInt(_)
        | Value::Double(_)
        | Value::Bytes(_) => value,
        Value::String(s) => Value::String(truncate_chars(s, max_len)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| clean_value(item, max_len))
                .collect(),
        ),
        Value::Map(entries) => Value::Map(clean_map(entries, max_len)),
        Value::Unsupported(opaque) => {
            diag::warn(
                LOGGER,
                &format!(
                    "Invalid type `{}` for attribute value. Expected one of bool, str, None, bytes, int, float or a Mapping or Sequence of those types. Value's __str__ method will be called if it exists, otherwise the value will be replaced with None.",
                    opaque.type_repr,
                ),
            );
            opaque.text.map_or(Value::Null, Value::String)
        }
        Value::Rejected => Value::Null,
    }
}

/// The mapping branch of `_clean_attribute_value`: entries with an empty key are dropped with a
/// warning, values are cleaned.
fn clean_map(entries: Vec<(String, Value)>, max_len: Option<usize>) -> Vec<(String, Value)> {
    let mut cleaned = Vec::with_capacity(entries.len());
    for (key, value) in entries {
        if key.is_empty() {
            warn_invalid_mapping_key(&key);
            continue;
        }
        cleaned.push((key, clean_value(value, max_len)));
    }
    cleaned
}

fn warn_invalid_mapping_key(key: &str) {
    diag::warn(
        LOGGER,
        &format!("invalid attribute key `{key}`. must be non-empty string. Dropping key from attributes."),
    );
}

/// The `TypeError` Python raises when a frozen `BoundedAttributes` is modified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Immutable;

impl fmt::Display for Immutable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Cannot mutate immutable BoundedAttributes")
    }
}

impl std::error::Error for Immutable {}

/// `BoundedAttributes`: an insertion-ordered attribute map that cleans every value, holds at
/// most `maxlen` entries and counts what it dropped.
///
/// `PartialEq` is Python mapping equality: order and bookkeeping (`dropped`, limits) are
/// ignored and `1 == True == 1.0`.
#[derive(Clone, Debug, Default)]
pub struct BoundedAttributes {
    maxlen: Option<usize>,
    max_value_len: Option<usize>,
    entries: Vec<(String, Value)>,
    dropped: usize,
    immutable: bool,
    /// Number of key/value pairs offered through `set*`, valid or not: the "is the original
    /// `attributes` argument non-empty" information `_is_valid_link` needs.
    attempted: usize,
}

impl PartialEq for BoundedAttributes {
    fn eq(&self, other: &Self) -> bool {
        self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .all(|(k, v)| other.get(k).is_some_and(|ov| v.py_eq(ov)))
    }
}

impl BoundedAttributes {
    /// An empty, mutable map: `BoundedAttributes(maxlen=..., max_value_len=...)`. `None` limits
    /// are unbounded.
    pub fn new(maxlen: Option<usize>, max_value_len: Option<usize>) -> Self {
        BoundedAttributes {
            maxlen,
            max_value_len,
            ..Self::default()
        }
    }

    /// `BoundedAttributes(maxlen, attributes, max_value_len=...)`: the items go through
    /// `_set_items` (cleaned, bounded, counted in [`attempted`](Self::attempted)).
    pub fn from_items(
        maxlen: Option<usize>,
        max_value_len: Option<usize>,
        items: impl IntoIterator<Item = (String, Value)>,
    ) -> Self {
        let items = items.into_iter();
        let mut attributes = Self::new(maxlen, max_value_len);
        let expected = items.size_hint().0;
        attributes
            .entries
            .reserve_exact(maxlen.map_or(expected, |max| expected.min(max)));
        attributes.offer_all(items);
        attributes
    }

    /// The same map, frozen (`immutable=True`): every later `set*` fails with [`Immutable`].
    #[must_use]
    pub fn frozen(mut self) -> Self {
        self.freeze();
        self
    }

    /// Freezes the map in place (what `Span.end` does to its attributes).
    pub fn freeze(&mut self) {
        self.immutable = true;
    }

    /// `__setitem__`: cleans the value, then deletes-and-reinserts the key or evicts the oldest
    /// entry. `Err(Immutable)` when frozen.
    pub fn set(&mut self, key: impl Into<String>, value: Value) -> Result<(), Immutable> {
        if self.immutable {
            return Err(Immutable);
        }
        self.offer(key.into(), value);
        Ok(())
    }

    /// `_set_items`. `Err(Immutable)` when frozen, before any item is looked at.
    pub fn set_items(
        &mut self,
        items: impl IntoIterator<Item = (String, Value)>,
    ) -> Result<(), Immutable> {
        if self.immutable {
            return Err(Immutable);
        }
        self.offer_all(items);
        Ok(())
    }

    /// The `__setitem__` body past the immutability check.
    fn offer(&mut self, key: String, value: Value) {
        self.attempted += 1;
        if self.maxlen == Some(0) || matches!(value, Value::Rejected) {
            self.dropped += 1;
            return;
        }
        if key.is_empty() {
            diag::warn(
                LOGGER,
                "invalid key ``. must be non-empty string. Dropping key from attributes.",
            );
            self.dropped += 1;
            return;
        }
        self.insert_cleaned(key, clean_value(value, self.max_value_len));
    }

    /// The `_set_items` body past the immutability check. Items are cleaned and inserted one
    /// by one: the SDK cleans them all first, so only the order of the warnings differs.
    fn offer_all(&mut self, items: impl IntoIterator<Item = (String, Value)>) {
        for (key, value) in items {
            self.attempted += 1;
            if self.maxlen == Some(0) || matches!(value, Value::Rejected) {
                self.dropped += 1;
            } else if key.is_empty() {
                warn_invalid_mapping_key(&key);
                self.dropped += 1;
            } else {
                self.insert_cleaned(key, clean_value(value, self.max_value_len));
            }
        }
    }

    /// `_setitem_locked`.
    fn insert_cleaned(&mut self, key: String, value: Value) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries.remove(pos);
        }
        if self.maxlen.is_some_and(|max| self.entries.len() >= max) {
            diag::warn(
                LOGGER,
                "Attributes dict is full. Dropping the oldest key-value pair from attributes to make space for the new key-value pair.",
            );
            self.entries.remove(0);
            self.dropped += 1;
        }
        self.entries.push((key, value));
    }

    /// The value stored under `key`.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Whether `key` is present.
    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.iter().any(|(k, _)| k == key)
    }

    /// The entries in insertion order (a re-set key moves to the end).
    pub fn iter(&self) -> impl Iterator<Item = &(String, Value)> {
        self.entries.iter()
    }

    /// The entries in insertion order, as a slice.
    pub fn entries(&self) -> &[(String, Value)] {
        &self.entries
    }

    /// Consumes the map, keeping only its entries.
    pub fn into_entries(self) -> Vec<(String, Value)> {
        self.entries
    }

    /// Number of stored entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no entry is stored.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of entries evicted or refused because the map was full (`dropped`).
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// How many pairs were offered to `set*`, accepted or not. A link whose attributes were all
    /// rejected still "had attributes" for `_is_valid_link`.
    pub fn attempted(&self) -> usize {
        self.attempted
    }

    /// The entry limit (`None`: unbounded).
    pub fn maxlen(&self) -> Option<usize> {
        self.maxlen
    }

    /// The string length limit (`None`: unbounded).
    pub fn max_value_len(&self) -> Option<usize> {
        self.max_value_len
    }

    /// Whether the map is frozen.
    pub fn is_immutable(&self) -> bool {
        self.immutable
    }
}

/// `BoundedList`: an append-only list that drops its OLDEST element when full and counts drops.
#[derive(Clone, Debug, PartialEq)]
pub struct BoundedVec<T> {
    maxlen: Option<usize>,
    items: VecDeque<T>,
    dropped: usize,
}

impl<T> BoundedVec<T> {
    /// An empty list holding at most `maxlen` items (`None`: unbounded).
    pub fn new(maxlen: Option<usize>) -> Self {
        BoundedVec {
            maxlen,
            items: VecDeque::new(),
            dropped: 0,
        }
    }

    /// `BoundedList.from_seq(maxlen, seq)`.
    pub fn from_seq(maxlen: Option<usize>, seq: impl IntoIterator<Item = T>) -> Self {
        let mut list = Self::new(maxlen);
        list.extend(seq);
        list
    }

    /// Appends `item`, evicting the oldest one when the list is full. With `maxlen == Some(0)`
    /// the item is counted as dropped and not stored.
    pub fn push(&mut self, item: T) {
        if self.maxlen == Some(self.items.len()) {
            self.dropped += 1;
            if self.items.pop_front().is_none() {
                return;
            }
        }
        self.items.push_back(item);
    }

    /// [`push`](Self::push) for every item, in order.
    pub fn extend(&mut self, iter: impl IntoIterator<Item = T>) {
        for item in iter {
            self.push(item);
        }
    }

    /// The items from oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.items.iter()
    }

    /// The `index`-th oldest item.
    pub fn get(&self, index: usize) -> Option<&T> {
        self.items.get(index)
    }

    /// Number of stored items.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether no item is stored.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Number of items evicted or refused because the list was full.
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// The item limit (`None`: unbounded).
    pub fn maxlen(&self) -> Option<usize> {
        self.maxlen
    }
}

#[cfg(test)]
#[allow(
    clippy::needless_range_loop,
    clippy::identity_op,
    reason = "the index loops and `x * 1` terms mirror the Python tests line by line"
)]
mod tests {
    use super::*;
    use crate::value::Opaque;

    fn s(v: &str) -> Value {
        Value::String(v.to_owned())
    }
    fn arr(v: Vec<Value>) -> Value {
        Value::Array(v)
    }
    fn base() -> Vec<(String, Value)> {
        vec![
            ("name".into(), s("Firulais")),
            ("age".into(), Value::Int(7)),
            ("weight".into(), Value::Int(13)),
            ("vaccinated".into(), Value::Bool(true)),
        ]
    }
    fn no_str_no_repr() -> Value {
        Value::Unsupported(Opaque {
            type_repr: "<class '_NoStrNoReprObject'>".to_owned(),
            text: None,
        })
    }

    // ported from opentelemetry-api/tests/attributes/test_attributes.py::TestBoundedAttributes::test_clean_attribute_value_with_various_params
    #[test]
    fn test_clean_attribute_value_with_various_params() {
        // an object without `__str__`/`__repr__` becomes None; only `type(value)` is in the text
        let (cleaned, logs) = diag::capture(|| clean_value(no_str_no_repr(), None));
        assert_eq!(cleaned, Value::Null);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].logger, "opentelemetry.attributes");
        assert!(logs[0]
            .message
            .contains("Expected one of bool, str, None, bytes, int, float"));
        assert!(logs[0]
            .message
            .starts_with("Invalid type `<class '_NoStrNoReprObject'>` for attribute value."));

        let valid_primitive_sequence =
            vec![Value::Int(1), Value::Double(2.2), Value::Null, s("cookie")];
        assert_eq!(
            clean_value(arr(valid_primitive_sequence.clone()), None),
            arr(valid_primitive_sequence.clone())
        );
        for valid_primitive in valid_primitive_sequence {
            assert_eq!(clean_value(valid_primitive.clone(), None), valid_primitive);
        }

        assert_eq!(
            clean_value(Value::Bytes(b"hello".to_vec()), Some(4)),
            Value::Bytes(b"hello".to_vec())
        );

        let (cleaned, logs) = diag::capture(|| clean_value(s(&"a".repeat(1000)), Some(5)));
        assert_eq!(cleaned, s("aaaaa"));
        assert_eq!(logs.len(), 1);
        assert_eq!(
            logs[0].message,
            "String attribute value exceeds max length of 5, truncating."
        );

        let (cleaned, _) = diag::capture(|| {
            clean_value(
                arr(vec![
                    s("a"),
                    Value::Int(2),
                    no_str_no_repr(),
                    Value::Null,
                    Value::Bytes(vec![0xff]),
                ]),
                None,
            )
        });
        assert_eq!(
            cleaned,
            arr(vec![
                s("a"),
                Value::Int(2),
                Value::Null,
                Value::Null,
                Value::Bytes(vec![0xff])
            ])
        );

        // keys are `String` in Rust: the key conversions of the Python test belong to the
        // binding (`tests/conformance/rustotel_specific/test_attribute_cleaning.py`)
        let mapping = Value::Map(vec![
            ("a".to_owned(), Value::Int(1)),
            ("c".to_owned(), Value::Int(3)),
            ("d".to_owned(), arr(vec![Value::Int(2), Value::Int(3)])),
            ("bytes".to_owned(), Value::Bytes(vec![0xff])),
        ]);
        assert_eq!(clean_value(mapping.clone(), None), mapping);
    }

    // ported from opentelemetry-api/tests/attributes/test_attributes.py::TestBoundedAttributes::test_wsgi_request_conversion_to_string
    #[test]
    fn test_wsgi_request_conversion_to_string() {
        let request = Value::Unsupported(Opaque {
            type_repr: "<class 'DummyWSGIRequest'>".to_owned(),
            text: Some("<DummyWSGIRequest method=GET path=/example/>".to_owned()),
        });
        let (cleaned, logs) = diag::capture(|| clean_value(request, None));
        assert_eq!(cleaned, s("<DummyWSGIRequest method=GET path=/example/>"));
        assert_eq!(logs.len(), 1);
    }

    #[test]
    fn values_are_kept_not_rejected() {
        let nested = arr(vec![
            Value::Map(vec![("k".into(), arr(vec![Value::Int(1), s("x")]))]),
            arr(vec![Value::Int(1), Value::Bool(true), Value::Null]),
            Value::Bytes(vec![0xd8, 0xe1]),
        ]);
        let (cleaned, logs) = diag::capture(|| clean_value(nested.clone(), None));
        assert_eq!(cleaned, nested);
        assert!(logs.is_empty());
        let big = Value::BigInt("123456789012345678901234567890".to_owned());
        assert_eq!(clean_value(big.clone(), Some(3)), big);
    }

    #[test]
    fn strings_are_truncated_by_characters_at_any_depth() {
        let (cleaned, logs) = diag::capture(|| {
            clean_value(
                Value::Map(vec![
                    ("k".to_owned(), s("héllo")),
                    (
                        "l".to_owned(),
                        arr(vec![s("héllo"), Value::Bytes(b"abcd".to_vec())]),
                    ),
                ]),
                Some(3),
            )
        });
        assert_eq!(
            cleaned,
            Value::Map(vec![
                ("k".to_owned(), s("hél")),
                (
                    "l".to_owned(),
                    arr(vec![s("hél"), Value::Bytes(b"abcd".to_vec())])
                ),
            ])
        );
        assert_eq!(logs.len(), 2);
        let (cleaned, logs) = diag::capture(|| clean_value(s("héllo"), Some(5)));
        assert_eq!(cleaned, s("héllo"));
        assert!(logs.is_empty());
    }

    #[test]
    fn a_mapping_entry_with_an_empty_key_is_dropped_with_a_warning() {
        let (cleaned, logs) = diag::capture(|| {
            clean_value(
                Value::Map(vec![
                    ("".to_owned(), Value::Int(1)),
                    ("k".to_owned(), Value::Int(2)),
                ]),
                None,
            )
        });
        assert_eq!(cleaned, Value::Map(vec![("k".to_owned(), Value::Int(2))]));
        assert_eq!(
            logs[0].message,
            "invalid attribute key ``. must be non-empty string. Dropping key from attributes."
        );
    }

    // ported from opentelemetry-api/tests/attributes/test_attributes.py::TestBoundedAttributes::test_same_key_value_overwritten
    #[test]
    fn test_same_key_value_overwritten() {
        let mut bdict =
            BoundedAttributes::from_items(Some(1), None, vec![("name".into(), s("Firulais"))]);
        assert_eq!(bdict.get("name"), Some(&s("Firulais")));
        assert_eq!(bdict.dropped(), 0);
        bdict.set("name", s("Bruno")).unwrap();
        assert_eq!(bdict.get("name"), Some(&s("Bruno")));
        assert_eq!(bdict.dropped(), 0);
    }

    // ported from opentelemetry-api/tests/attributes/test_attributes.py::TestBoundedAttributes::test_invalid_key_not_used
    #[test]
    fn test_invalid_key_not_used() {
        // only the empty key is expressible with `String` keys; the other invalid keys of the
        // Python test reach the core as `Value::Rejected`
        let mut bdict = BoundedAttributes::new(Some(50), None);
        let (_, logs) = diag::capture(|| bdict.set("", Value::Int(2)).unwrap());
        assert_eq!(logs.len(), 1);
        assert_eq!(
            logs[0].message,
            "invalid key ``. must be non-empty string. Dropping key from attributes."
        );
        assert!(bdict.is_empty());
        assert_eq!(bdict.dropped(), 1);
        bdict.set("1", Value::Rejected).unwrap();
        assert!(bdict.is_empty());
        assert_eq!(bdict.dropped(), 2);
    }

    // ported from opentelemetry-api/tests/attributes/test_attributes.py::TestBoundedAttributes::test_maxlen_reached
    #[test]
    fn test_maxlen_reached() {
        let mut bdict =
            BoundedAttributes::from_items(Some(1), None, vec![("first".into(), s("value"))]);
        let (_, logs) = diag::capture(|| bdict.set("second", s("another")).unwrap());
        assert!(logs[0]
            .message
            .starts_with("Attributes dict is full. Dropping the oldest"));
        assert!(!bdict.contains_key("first"));
        assert_eq!(bdict.get("second"), Some(&s("another")));
        assert_eq!(bdict.dropped(), 1);
    }

    // ported from opentelemetry-api/tests/attributes/test_attributes.py::TestBoundedAttributes::test_base_copy_isolated_and_len_works
    #[test]
    fn test_base_copy_isolated_and_len_works() {
        let dic_len = base().len();
        let bdict = BoundedAttributes::from_items(Some(dic_len), None, base()).frozen();
        assert_eq!(bdict.len(), dic_len);
        for (k, v) in base() {
            assert_eq!(bdict.get(&k), Some(&v));
        }
        assert_eq!(bdict.iter().count(), dic_len);
    }

    // ported from opentelemetry-api/tests/attributes/test_attributes.py::TestBoundedAttributes::test_basic_insertion_update_iteration_and_deletion
    #[test]
    fn test_basic_insertion_update_iteration_and_deletion() {
        let dic_len = base().len();
        let mut bdict = BoundedAttributes::new(Some(dic_len), None);
        assert_eq!(bdict.len(), 0);
        for (k, v) in base() {
            bdict.set(&k, v).unwrap();
        }
        assert_eq!(bdict.len(), dic_len);
        assert_eq!(bdict.dropped(), 0);
        for (k, v) in base() {
            assert_eq!(bdict.get(&k), Some(&v));
        }
        // updating an existing element should not drop
        bdict.set("name", s("Bruno")).unwrap();
        assert_eq!(bdict.dropped(), 0);
        // an updated key moves to the end
        assert_eq!(bdict.iter().last().unwrap().0, "name");

        // try to append more elements
        for (k, v) in base() {
            bdict.set(format!("new-{k}"), v).unwrap();
        }
        assert_eq!(bdict.len(), dic_len);
        assert_eq!(bdict.dropped(), dic_len);

        // elements in the dict are the new ones
        for (k, v) in base() {
            assert_eq!(bdict.get(&format!("new-{k}")), Some(&v));
        }
        assert!(bdict.get("name").is_none());
    }

    // ported from opentelemetry-api/tests/attributes/test_attributes.py::TestBoundedAttributes::test_immutable
    #[test]
    fn test_immutable() {
        let mut bdict = BoundedAttributes::from_items(None, None, Vec::new()).frozen();
        assert_eq!(
            bdict.set("should-not-work", s("dict immutable")),
            Err(Immutable)
        );
        assert_eq!(
            bdict.set_items(vec![("a".to_owned(), Value::Int(1))]),
            Err(Immutable)
        );
        assert_eq!(
            Immutable.to_string(),
            "Cannot mutate immutable BoundedAttributes"
        );
        assert!(bdict.is_empty());
    }

    // ported from opentelemetry-api/tests/attributes/test_attributes.py::TestBoundedAttributes::test_deepcopy
    #[test]
    fn test_deepcopy() {
        let mut bdict = BoundedAttributes::from_items(Some(4), None, base());
        let mut copy = bdict.clone();
        for (k, v) in bdict.iter() {
            assert_eq!(copy.get(k), Some(v));
        }
        assert_eq!(copy.dropped(), bdict.dropped());
        assert_eq!(copy.maxlen(), bdict.maxlen());
        assert_eq!(copy.max_value_len(), bdict.max_value_len());
        copy.set("name", s("Bob")).unwrap();
        assert_ne!(copy.get("name"), bdict.get("name"));
        bdict.set("age", Value::Int(99)).unwrap();
        assert_ne!(bdict.get("age"), copy.get("age"));
    }

    // ported from opentelemetry-api/tests/attributes/test_attributes.py::TestBoundedAttributes::test_deepcopy_preserves_immutability
    #[test]
    fn test_deepcopy_preserves_immutability() {
        let bdict = BoundedAttributes::from_items(Some(4), None, base()).frozen();
        let mut copy = bdict.clone();
        assert_eq!(copy.set("invalid", s("invalid")), Err(Immutable));
    }

    #[test]
    fn items_are_counted_and_every_value_is_stored() {
        let mut b = BoundedAttributes::new(None, None);
        b.set("any", Value::Map(vec![])).unwrap();
        b.set("none", Value::Null).unwrap();
        b.set_items(vec![
            ("".to_owned(), Value::Int(1)),
            ("ok".to_owned(), Value::Int(1)),
            ("rejected".to_owned(), Value::Rejected),
        ])
        .unwrap();
        assert_eq!((b.len(), b.attempted(), b.dropped()), (3, 5, 2));
        assert_eq!(b.get("none"), Some(&Value::Null));
        let z = BoundedAttributes::from_items(Some(0), None, base()).frozen();
        assert_eq!((z.len(), z.attempted(), z.dropped()), (0, 4, 4));
        assert_eq!(
            BoundedAttributes::from_items(None, None, vec![])
                .frozen()
                .attempted(),
            0
        );
    }

    #[test]
    fn zero_maxlen_drops_before_validation() {
        let mut b = BoundedAttributes::new(Some(0), None);
        let (_, logs) = diag::capture(|| {
            b.set("", Value::Null).unwrap();
            b.set("k2", Value::Int(1)).unwrap();
            b.set_items(vec![
                ("a".to_owned(), Value::Int(1)),
                ("".to_owned(), Value::Int(2)),
            ])
            .unwrap();
        });
        assert!(logs.is_empty());
        assert_eq!(b.len(), 0);
        assert_eq!(b.dropped(), 4);
    }

    #[test]
    fn existing_key_is_reinserted_at_the_end_and_full_evicts_oldest() {
        let mut b = BoundedAttributes::new(Some(3), None);
        for (k, v) in [("a", 1), ("b", 2), ("c", 3)] {
            b.set(k, Value::Int(v)).unwrap();
        }
        let (_, logs) = diag::capture(|| b.set("a", Value::Int(10)).unwrap());
        assert!(logs.is_empty(), "full + existing key: no eviction");
        assert_eq!(b.dropped(), 0);
        let keys: Vec<_> = b.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["b", "c", "a"]);
        let (_, logs) = diag::capture(|| b.set("d", Value::Int(4)).unwrap());
        assert_eq!(
            logs[0].message,
            "Attributes dict is full. Dropping the oldest key-value pair from attributes to make space for the new key-value pair."
        );
        assert_eq!(b.dropped(), 1);
        let keys: Vec<_> = b.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["c", "a", "d"]);
        assert_eq!(b.get("a"), Some(&Value::Int(10)));
    }

    #[test]
    fn set_items_cleans_and_bounds() {
        let mut b = BoundedAttributes::new(Some(2), Some(3));
        let (_, logs) = diag::capture(|| {
            b.set_items(vec![
                ("a".to_owned(), s("xxxxx")),
                ("b".to_owned(), Value::Int(1)),
                ("c".to_owned(), Value::Bool(true)),
            ])
            .unwrap();
        });
        assert_eq!(b.dropped(), 1);
        assert_eq!(logs.len(), 2);
        assert_eq!(
            b.entries(),
            &[
                ("b".to_owned(), Value::Int(1)),
                ("c".to_owned(), Value::Bool(true))
            ]
        );
        assert_eq!(b.get("a"), None);
    }

    #[test]
    fn equality_is_mapping_equality() {
        let a = BoundedAttributes::from_items(
            None,
            None,
            vec![("a".into(), Value::Int(1)), ("b".into(), s("x"))],
        )
        .frozen();
        let b = BoundedAttributes::from_items(
            Some(5),
            None,
            vec![("b".into(), s("x")), ("a".into(), Value::Double(1.0))],
        );
        assert_eq!(a, b);
        let c =
            BoundedAttributes::from_items(None, None, vec![("a".into(), Value::Int(1))]).frozen();
        assert_ne!(a, c);
    }

    const LIST_BASE: [i32; 16] = [
        52, 36, 53, 29, 54, 99, 56, 48, 22, 35, 21, 65, 10, 95, 42, 60,
    ];

    // ported from opentelemetry-sdk/tests/test_util.py::TestBoundedList::test_raises
    #[test]
    fn bounded_list_test_raises() {
        // `BoundedList(-1)` is unrepresentable (usize); out-of-range access is `None`
        let mut blist = BoundedVec::new(Some(4));
        blist.push(37);
        blist.push(13);
        assert_eq!(blist.get(2), None);
        assert_eq!(blist.get(4), None);
    }

    // ported from opentelemetry-sdk/tests/test_util.py::TestBoundedList::test_from_seq
    #[test]
    fn bounded_list_test_from_seq() {
        let list_len = LIST_BASE.len();
        let mut base_copy = LIST_BASE.to_vec();
        let blist = BoundedVec::from_seq(Some(list_len), base_copy.clone());
        assert_eq!(blist.len(), list_len);
        for (idx, v) in base_copy.iter_mut().enumerate() {
            *v *= idx as i32;
        }
        for idx in 0..list_len {
            assert_eq!(blist.get(idx), Some(&LIST_BASE[idx]));
        }
        assert_eq!(blist.iter().count(), list_len);
        // sequence too big
        let blist = BoundedVec::from_seq(Some(list_len / 2), base_copy);
        assert_eq!(blist.len(), list_len / 2);
        assert_eq!(blist.dropped(), list_len - list_len / 2);
    }

    // ported from opentelemetry-sdk/tests/test_util.py::TestBoundedList::test_append_no_drop
    #[test]
    fn bounded_list_test_append_no_drop() {
        let list_len = LIST_BASE.len();
        let mut blist = BoundedVec::new(Some(list_len));
        assert_eq!(blist.len(), 0);
        for item in LIST_BASE {
            blist.push(item);
        }
        assert_eq!(blist.len(), list_len);
        assert_eq!(blist.dropped(), 0);
        for idx in 0..list_len {
            assert_eq!(blist.get(idx), Some(&LIST_BASE[idx]));
        }
        for (idx, val) in blist.iter().enumerate() {
            assert_eq!(*val, LIST_BASE[idx]);
        }
    }

    // ported from opentelemetry-sdk/tests/test_util.py::TestBoundedList::test_append_drop
    #[test]
    fn bounded_list_test_append_drop() {
        let list_len = LIST_BASE.len();
        let mut blist = BoundedVec::from_seq(Some(list_len), LIST_BASE);
        for val in LIST_BASE {
            blist.push(2 * val);
        }
        assert_eq!(blist.len(), list_len);
        assert_eq!(blist.dropped(), list_len);
        for idx in 0..list_len {
            assert_eq!(blist.get(idx), Some(&(2 * LIST_BASE[idx])));
        }
    }

    // ported from opentelemetry-sdk/tests/test_util.py::TestBoundedList::test_extend_no_drop
    #[test]
    fn bounded_list_test_extend_no_drop() {
        let list_len = LIST_BASE.len();
        let mut blist = BoundedVec::new(Some(list_len));
        assert_eq!(blist.len(), 0);
        blist.extend(LIST_BASE);
        assert_eq!(blist.len(), list_len);
        assert_eq!(blist.dropped(), 0);
        for idx in 0..list_len {
            assert_eq!(blist.get(idx), Some(&LIST_BASE[idx]));
        }
        for (idx, val) in blist.iter().enumerate() {
            assert_eq!(*val, LIST_BASE[idx]);
        }
    }

    // ported from opentelemetry-sdk/tests/test_util.py::TestBoundedList::test_extend_drop
    #[test]
    fn bounded_list_test_extend_drop() {
        let list_len = LIST_BASE.len();
        let mut blist = BoundedVec::from_seq(Some(list_len), LIST_BASE);
        let other_list = [13, 37, 51, 91];
        blist.extend(other_list);
        assert_eq!(blist.len(), list_len);
        assert_eq!(blist.dropped(), other_list.len());
    }

    // ported from opentelemetry-sdk/tests/test_util.py::TestBoundedList::test_no_limit
    #[test]
    fn bounded_list_test_no_limit() {
        let mut blist = BoundedVec::new(None);
        for num in 0..100 {
            blist.push(num);
        }
        for num in 0..100 {
            assert_eq!(blist.get(num), Some(&num));
        }
    }

    // ported from opentelemetry-sdk/tests/test_util.py::TestBoundedList::test_deepcopy
    #[test]
    fn bounded_list_test_deepcopy() {
        let mut blist = BoundedVec::new(Some(10));
        blist.push(vec![1]);
        blist.push(vec![2, 3]);
        let copy = blist.clone();
        assert_eq!(
            copy.iter().collect::<Vec<_>>(),
            blist.iter().collect::<Vec<_>>()
        );
        assert_eq!(copy.dropped(), blist.dropped());
        assert_eq!(copy.maxlen(), blist.maxlen());
    }

    #[test]
    fn bounded_vec_zero_maxlen_drops_everything() {
        let mut zero = BoundedVec::new(Some(0));
        zero.push(1);
        zero.extend([2, 3]);
        assert!(zero.is_empty());
        assert_eq!(zero.dropped(), 3);
    }
}
