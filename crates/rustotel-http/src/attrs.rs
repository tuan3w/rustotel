// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! The insertion-ordered attribute list the stock code builds as a `dict`.

use std::borrow::Cow;

/// One attribute value: the only two types the HTTP instrumentation emits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttrValue<'a> {
    /// A string, borrowed from the request wherever possible.
    Str(Cow<'a, str>),
    /// An integer (ports, status codes).
    Int(i64),
}

impl AttrValue<'_> {
    /// The string payload, if this is a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            Self::Int(_) => None,
        }
    }

    /// The integer payload, if this is an integer.
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            Self::Str(_) => None,
        }
    }
}

impl<'a> From<&'a str> for AttrValue<'a> {
    fn from(text: &'a str) -> Self {
        Self::Str(Cow::Borrowed(text))
    }
}

impl From<String> for AttrValue<'_> {
    fn from(text: String) -> Self {
        Self::Str(Cow::Owned(text))
    }
}

impl<'a> From<Cow<'a, str>> for AttrValue<'a> {
    fn from(text: Cow<'a, str>) -> Self {
        Self::Str(text)
    }
}

impl From<i64> for AttrValue<'_> {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

/// Attributes in insertion order, mirroring the stock `dict`.
///
/// The order is observable (it becomes the OTLP attribute order), so it is part of the
/// contract. [`push`](Self::push) never deduplicates: the producers in this crate emit each key
/// at most once, exactly like the stock code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attributes<'a>(Vec<(&'static str, AttrValue<'a>)>);

impl<'a> Attributes<'a> {
    /// An empty list.
    pub fn new() -> Self {
        Self(Vec::new())
    }

    /// An empty list with room for `capacity` attributes.
    pub fn with_capacity(capacity: usize) -> Self {
        Self(Vec::with_capacity(capacity))
    }

    /// Appends `value` under `key` after every existing attribute.
    pub fn push(&mut self, key: &'static str, value: impl Into<AttrValue<'a>>) {
        self.0.push((key, value.into()));
    }

    /// The value stored under `key`, if any.
    pub fn get(&self, key: &str) -> Option<&AttrValue<'a>> {
        self.0.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    /// The attributes in insertion order.
    pub fn iter(&self) -> std::slice::Iter<'_, (&'static str, AttrValue<'a>)> {
        self.0.iter()
    }

    /// Number of attributes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are no attributes.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Consumes the list into its `(key, value)` pairs, in insertion order.
    pub fn into_vec(self) -> Vec<(&'static str, AttrValue<'a>)> {
        self.0
    }
}

impl<'s, 'a> IntoIterator for &'s Attributes<'a> {
    type Item = &'s (&'static str, AttrValue<'a>);
    type IntoIter = std::slice::Iter<'s, (&'static str, AttrValue<'a>)>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_keeps_insertion_order_and_get_finds_by_key() {
        let mut attrs = Attributes::with_capacity(3);
        assert!(attrs.is_empty());
        attrs.push("b", "x");
        attrs.push("a", 7);
        attrs.push("c", String::from("owned"));
        attrs.push("d", Cow::Borrowed("cow"));
        assert_eq!(attrs.len(), 4);
        let keys: Vec<_> = attrs.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, ["b", "a", "c", "d"]);
        assert_eq!(attrs.get("a"), Some(&AttrValue::Int(7)));
        assert_eq!(attrs.get("c").and_then(AttrValue::as_str), Some("owned"));
        assert_eq!(attrs.get("a").and_then(AttrValue::as_int), Some(7));
        assert_eq!(attrs.get("b").and_then(AttrValue::as_int), None);
        assert_eq!(attrs.get("a").and_then(AttrValue::as_str), None);
        assert_eq!(attrs.get("missing"), None);
        assert_eq!((&attrs).into_iter().count(), 4);
        assert_eq!(attrs.into_vec().len(), 4);
    }

    #[test]
    fn new_is_empty() {
        assert!(Attributes::new().is_empty());
    }
}
