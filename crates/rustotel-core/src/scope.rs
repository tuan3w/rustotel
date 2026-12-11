// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `InstrumentationScope` of `sdk/util/instrumentation.py`.
//!
//! Its identity (name, version, schema url, attributes) is the key `TracerProvider.get_tracer`
//! caches tracers by (`sdk/trace/__init__.py`).

use crate::attributes::BoundedAttributes;
use crate::value::{py_repr, py_str_repr, Value};
use std::fmt;

/// The instrumentation library a tracer belongs to.
///
/// `PartialEq` mirrors `InstrumentationScope.__eq__`: `(name, version, schema_url)` plus the
/// attributes as a mapping (order-insensitive, Python `==`), a missing schema url equal to `""`.
#[derive(Clone, Debug, Default)]
pub struct InstrumentationScope {
    /// Library name (the module name for `get_tracer(__name__)`).
    pub name: String,
    /// Library version; `""` when absent.
    pub version: String,
    /// Schema url; `None` and `Some("")` are the same scope.
    pub schema_url: Option<String>,
    /// Already cleaned attributes in insertion order; none and empty are equivalent.
    pub attributes: Vec<(String, Value)>,
}

impl InstrumentationScope {
    /// A scope without attributes. A missing `version` is stored as `""`, like `get_tracer`
    /// normalises it.
    pub fn new(name: &str, version: Option<&str>, schema_url: Option<&str>) -> Self {
        InstrumentationScope {
            name: name.to_owned(),
            version: version.unwrap_or_default().to_owned(),
            schema_url: schema_url.map(str::to_owned),
            attributes: Vec::new(),
        }
    }

    /// A scope with attributes, which go through `BoundedAttributes(attributes=...)`: cleaned
    /// like span attributes, rejected ones logged.
    pub fn with_attributes(
        name: &str,
        version: Option<&str>,
        schema_url: Option<&str>,
        attributes: Vec<(String, Value)>,
    ) -> Self {
        InstrumentationScope {
            attributes: BoundedAttributes::from_items(None, None, attributes).into_entries(),
            ..Self::new(name, version, schema_url)
        }
    }

    /// The `schema_url` property: `""` when absent.
    pub fn schema_url(&self) -> &str {
        self.schema_url.as_deref().unwrap_or_default()
    }
}

impl PartialEq for InstrumentationScope {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.version == other.version
            && self.schema_url() == other.schema_url()
            && self.attributes.len() == other.attributes.len()
            && self.attributes.iter().all(|(k, v)| {
                other
                    .attributes
                    .iter()
                    .any(|(k2, v2)| k == k2 && v.py_eq(v2))
            })
    }
}

/// `InstrumentationScope.__repr__`.
impl fmt::Display for InstrumentationScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "InstrumentationScope({}, {}, {}, {{",
            self.name,
            self.version,
            self.schema_url()
        )?;
        for (i, (key, value)) in self.attributes.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{}: {}", py_str_repr(key), py_repr(value))?;
        }
        f.write_str("})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_url_none_equals_empty() {
        let a = InstrumentationScope::new("n", Some("1"), None);
        let b = InstrumentationScope::new("n", Some("1"), Some(""));
        assert_eq!(a, b);
    }

    #[test]
    fn attributes_compare_as_mapping() {
        let a = InstrumentationScope::with_attributes(
            "n",
            None,
            None,
            vec![("a".into(), Value::Int(1)), ("b".into(), "x".into())],
        );
        let b = InstrumentationScope::with_attributes(
            "n",
            None,
            None,
            vec![("b".into(), "x".into()), ("a".into(), Value::Bool(true))],
        );
        assert_eq!(a, b, "dict equality ignores order and treats True == 1");
        let c = InstrumentationScope::with_attributes(
            "n",
            None,
            None,
            vec![("a".into(), Value::Int(2))],
        );
        assert_ne!(a, c);
    }

    #[test]
    fn identity_ignores_attributes_in_hash_but_not_eq() {
        let a = InstrumentationScope::with_attributes(
            "n",
            None,
            None,
            vec![("a".into(), Value::Int(1))],
        );
        let b = InstrumentationScope::new("n", None, None);
        assert_ne!(a, b);
    }
}
