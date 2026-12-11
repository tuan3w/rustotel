// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The attribute / `AnyValue` model.
//!
//! Mirrors what `_encode_value` of the Python OTLP encoder accepts
//! (`exporter/otlp/proto/common/_internal/__init__.py`), so it serves span attributes (after
//! attribute cleaning) and later log bodies. Also holds the Python `repr` and
//! `==` rules the SDK's log messages and mapping equality depend on.

use std::fmt::Write as _;

/// An attribute value as Python code would pass it to the SDK.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Value {
    /// Python `None`: an array element, or an empty `AnyValue`.
    Null,
    /// Python `bool`.
    Bool(bool),
    /// Python `int` that fits in `i64`.
    Int(i64),
    /// Python `float`.
    Double(f64),
    /// Python `str`.
    String(String),
    /// Python `bytes`, kept as bytes by attribute cleaning.
    Bytes(Vec<u8>),
    /// Python `list`/`tuple`, of any elements.
    Array(Vec<Value>),
    /// Python `dict`.
    Map(Vec<(String, Value)>),
    /// A value the host language cannot represent in this model (a Python object outside the
    /// attribute types). Attribute cleaning warns and replaces it with its text, or `Null`
    /// when it has none; it is never stored.
    Unsupported(Opaque),
    /// A placeholder for an entry of the attribute mapping the host language already refused
    /// and warned about (a key that is not a non-empty `str`). Attribute cleaning counts it in
    /// `dropped` and stores nothing.
    Rejected,
    /// A Python `int` outside `i64`, as its decimal string (`-?[0-9]+`, no leading zeros). A
    /// scalar of kind `int`: valid as an attribute value and as an element of a homogeneous
    /// `int` array, never truncated. The SDK keeps it in `span.attributes`; only the OTLP
    /// encoder rejects it ("Failed to encode key ...").
    BigInt(String),
}

/// What attribute cleaning needs of a host-language object it cannot represent.
#[derive(Clone, Debug, PartialEq)]
pub struct Opaque {
    /// The object's type as the SDK formats it into its warning (`str(type(value))`).
    pub type_repr: String,
    /// `str(value)`, when the object's type defines `__str__` or `__repr__`.
    pub text: Option<String>,
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}

impl From<i32> for Value {
    fn from(v: i32) -> Self {
        Value::Int(i64::from(v))
    }
}

impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Int(v)
    }
}

impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Double(v)
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::String(v.to_owned())
    }
}

impl From<String> for Value {
    fn from(v: String) -> Self {
        Value::String(v)
    }
}

impl From<Vec<Value>> for Value {
    fn from(v: Vec<Value>) -> Self {
        Value::Array(v)
    }
}

impl Value {
    /// Python `==` semantics, which is what `dict`/`tuple` equality uses: `True == 1 == 1.0`,
    /// sequences compare element-wise, mappings ignore order. (`PartialEq` stays structural.)
    pub(crate) fn py_eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Bytes(a), Value::Bytes(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.py_eq(y))
            }
            (Value::Map(a), Value::Map(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|(k, v)| b.iter().any(|(k2, v2)| k == k2 && v.py_eq(v2)))
            }
            (Value::Unsupported(a), Value::Unsupported(b)) => a == b,
            (Value::Rejected, Value::Rejected) => true,
            // Outside `i64`, so never equal to an `i64` or a bool. Python would also equate it
            // with a float holding that exact integer; the SDK never compares such values.
            (Value::BigInt(a), Value::BigInt(b)) => a == b,
            (a, b) => match (a.as_number(), b.as_number()) {
                (Some(x), Some(y)) => x.eq_py(y),
                _ => false,
            },
        }
    }

    fn as_number(&self) -> Option<Number> {
        match self {
            Value::Bool(b) => Some(Number::Int(i64::from(*b))),
            Value::Int(i) => Some(Number::Int(*i)),
            Value::Double(d) => Some(Number::Float(*d)),
            _ => None,
        }
    }
}

/// The numeric tower Python compares across (`bool` is an `int`).
#[derive(Clone, Copy)]
enum Number {
    Int(i64),
    Float(f64),
}

impl Number {
    fn eq_py(self, other: Number) -> bool {
        match (self, other) {
            (Number::Int(a), Number::Int(b)) => a == b,
            (Number::Float(a), Number::Float(b)) => a == b,
            (Number::Int(i), Number::Float(f)) | (Number::Float(f), Number::Int(i)) => {
                // Exact comparison like Python: a float equals an int only when it is that
                // integer. The range check makes the `as` cast lossless.
                f.is_finite()
                    && f.fract() == 0.0
                    && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&f)
                    && f as i64 == i
            }
        }
    }
}

/// Python `repr(float)`: shortest round-trip digits, `1.0`, `1e-05`, `1e+16`, `inf`, `nan`.
pub(crate) fn py_float_repr(f: f64) -> String {
    if f.is_nan() {
        return "nan".to_owned();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf" } else { "-inf" }.to_owned();
    }
    let s = format!("{f:?}");
    match s.split_once('e') {
        None => s,
        Some((mantissa, exp)) => {
            let (sign, digits) = match exp.strip_prefix('-') {
                Some(d) => ('-', d),
                None => ('+', exp),
            };
            format!("{mantissa}e{sign}{digits:0>2}")
        }
    }
}

/// Python `repr(str)` (used by `%r` in the SDK's warnings). Non-ASCII printable characters
/// are kept; control and whitespace characters other than a plain space are escaped.
pub(crate) fn py_str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c == ' ' || (!c.is_control() && !c.is_whitespace()) => out.push(c),
            c => {
                let n = u32::from(c);
                let _ = match n {
                    0..=0xff => write!(out, "\\x{n:02x}"),
                    0x100..=0xffff => write!(out, "\\u{n:04x}"),
                    _ => write!(out, "\\U{n:08x}"),
                };
            }
        }
    }
    out.push(quote);
    out
}

/// Python `repr()` of the value this models (`str` quoting, tuple/dict syntax); used where the
/// SDK formats attributes into log messages (`InstrumentationScope.__repr__`).
pub(crate) fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Int(i) => i.to_string(),
        Value::Double(d) => py_float_repr(*d),
        Value::String(s) => py_str_repr(s),
        Value::Bytes(b) => format!("b{}", py_str_repr(&String::from_utf8_lossy(b))),
        Value::Array(items) => match items.as_slice() {
            [one] => format!("({},)", py_repr(one)),
            _ => format!(
                "({})",
                items.iter().map(py_repr).collect::<Vec<_>>().join(", ")
            ),
        },
        Value::Map(entries) => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|(k, v)| format!("{}: {}", py_str_repr(k), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Unsupported(opaque) => opaque.type_repr.clone(),
        Value::Rejected => "<rejected>".to_owned(),
        Value::BigInt(digits) => digits.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_repr_matches_python() {
        assert_eq!(py_float_repr(0.5), "0.5");
        assert_eq!(py_float_repr(1.0), "1.0");
        assert_eq!(py_float_repr(0.0), "0.0");
        assert_eq!(py_float_repr(0.0001), "0.0001");
        assert_eq!(py_float_repr(0.00001), "1e-05");
        assert_eq!(py_float_repr(1.5e-7), "1.5e-07");
        assert_eq!(py_float_repr(1e-100), "1e-100");
        assert_eq!(py_float_repr(1e16), "1e+16");
        assert_eq!(py_float_repr(123456789.0), "123456789.0");
        assert_eq!(py_float_repr(f64::NAN), "nan");
        assert_eq!(py_float_repr(f64::NEG_INFINITY), "-inf");
        assert_eq!(py_float_repr(0.1 + 0.2), "0.30000000000000004");
    }

    #[test]
    fn str_repr_matches_python() {
        assert_eq!(py_str_repr("abc"), "'abc'");
        assert_eq!(py_str_repr("it's"), "\"it's\"");
        assert_eq!(py_str_repr("it's \"x\""), "'it\\'s \"x\"'");
        assert_eq!(py_str_repr("a\nb\\"), "'a\\nb\\\\'");
        assert_eq!(py_str_repr("\u{7}"), "'\\x07'");
        assert_eq!(py_str_repr("é日"), "'é日'");
    }

    #[test]
    fn python_equality_semantics() {
        assert!(Value::Bool(true).py_eq(&Value::Int(1)));
        assert!(Value::Int(1).py_eq(&Value::Double(1.0)));
        assert!(!Value::Int(1).py_eq(&Value::Double(1.5)));
        assert!(!Value::Double(f64::NAN).py_eq(&Value::Double(f64::NAN)));
        assert!(!Value::String("1".into()).py_eq(&Value::Int(1)));
        assert!(Value::Array(vec![Value::Int(1), Value::Null])
            .py_eq(&Value::Array(vec![Value::Double(1.0), Value::Null])));
        assert!(!Value::Array(vec![Value::Int(1)])
            .py_eq(&Value::Array(vec![Value::Int(1), Value::Int(1)])));
        assert!(!Value::Int(i64::MAX).py_eq(&Value::Double(9_223_372_036_854_775_808.0)));
    }

    #[test]
    fn repr_of_values() {
        assert_eq!(py_repr(&Value::Array(vec![Value::Int(1)])), "(1,)");
        assert_eq!(
            py_repr(&Value::Array(vec![Value::Bool(true), Value::Null])),
            "(True, None)"
        );
        assert_eq!(
            py_repr(&Value::Map(vec![("k".into(), Value::Double(1.0))])),
            "{'k': 1.0}"
        );
    }
}
