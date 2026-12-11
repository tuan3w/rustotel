// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Strings, attribute values and attribute mappings.
//!
//! `py_to_value` mirrors `_clean_attribute_value`
//! (`opentelemetry/attributes/__init__.py`, opentelemetry-python 1.45.3): `None`, `bool`, `int`,
//! `float`, `bytes` and `str` (and their subclasses) are kept, any `Sequence` becomes an array and
//! any `Mapping` a map, recursively; every other object is a [`Value::Unsupported`] that carries
//! what the core needs to warn and replace it by `str(value)` (or `None`). Mapping keys are
//! converted here because only Python can tell a key that is falsy, not a `str`, or has a custom
//! `__str__`: a key the SDK drops is warned about and, at the top level of an attribute mapping,
//! passed on as [`Value::Rejected`] so that it counts in `dropped`. An `int` outside `i64` is
//! `Value::BigInt(digits)` (kept like stock; the OTLP encoder skips it); lone surrogates in `str`
//! become U+FFFD (a Rust `String` cannot hold them; the stock exporter would raise). Nesting
//! deeper than [`MAX_NESTING`] raises `RecursionError` (stock: the interpreter's recursion limit).

use crate::cache::cache;
use pyo3::exceptions::{PyRecursionError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyBytes, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use rustotel_core::{Opaque, Value};
use std::collections::HashMap;

/// Nesting of sequences and mappings beyond which `RecursionError` is raised.
const MAX_NESTING: usize = 200;

/// `str` -> `String`; every lone surrogate (not representable in UTF-8) becomes ONE U+FFFD.
pub fn lossy(s: &Bound<'_, PyString>) -> String {
    if let Ok(valid) = s.to_str() {
        return valid.to_owned();
    }
    let encoded = s
        .call_method1("encode", ("utf-8", "surrogatepass"))
        .and_then(|bytes| Ok(bytes.cast_into::<PyBytes>()?));
    match encoded {
        Ok(bytes) => replace_surrogates(bytes.as_bytes()),
        Err(_) => s.to_string_lossy().into_owned(),
    }
}

/// UTF-8 produced by `surrogatepass`: the only invalid sequences are surrogates, three bytes
/// `ED A0..BF 80..BF` each.
fn replace_surrogates(mut rest: &[u8]) -> String {
    let mut out = String::with_capacity(rest.len());
    loop {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                out.push_str(valid);
                return out;
            }
            Err(err) => {
                let (valid, tail) = rest.split_at(err.valid_up_to());
                out.push_str(&String::from_utf8_lossy(valid));
                out.push('\u{FFFD}');
                let skip = match tail {
                    [0xED, 0xA0..=0xBF, 0x80..=0xBF, ..] => 3,
                    _ => err.error_len().unwrap_or(tail.len()),
                };
                rest = tail.get(skip..).unwrap_or_default();
            }
        }
    }
}

/// A `str` argument (name of a span/event) as `String`; `TypeError` for anything else.
pub fn str_arg(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(lossy(obj.cast::<PyString>()?))
}

/// `str(obj)` as `String`.
pub fn py_str(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(lossy(&obj.str()?))
}

/// `str(obj)`, or `None` for `None`.
pub fn opt_py_str(obj: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    if obj.is_none() {
        Ok(None)
    } else {
        py_str(obj).map(Some)
    }
}

/// `Optional[int]` nanosecond timestamp.
pub fn opt_ns(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Option<u64>> {
    match obj {
        Some(o) if !o.is_none() => Ok(Some(o.extract()?)),
        _ => Ok(None),
    }
}

/// `_is_non_custom_str`: whether the type of `obj` defines its own `__str__` or `__repr__`.
fn has_custom_str(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = obj.py();
    let cache = cache(py)?;
    let ty = obj.get_type();
    Ok(!ty.getattr("__str__")?.is(cache.object_str.bind(py))
        || !ty.getattr("__repr__")?.is(cache.object_repr.bind(py)))
}

fn type_repr(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    py_str(obj.get_type().as_any())
}

/// `warn_invalid_key`: the warning of `BoundedAttributes.__setitem__` for a key that is not a
/// non-empty `str`.
pub fn warn_invalid_key(key: &Bound<'_, PyAny>) -> PyResult<()> {
    rustotel_core::diag::warn(
        "opentelemetry.attributes",
        &format!(
            "invalid key `{}`. must be non-empty string. Dropping key from attributes.",
            py_str(key)?
        ),
    );
    Ok(())
}

/// A mapping key as `_clean_attribute_value` treats it: a `str` stays as it is (the core warns
/// about an empty one), another falsy key is dropped, any other key is replaced by its `str()`
/// when its type defines `__str__` or `__repr__` and dropped otherwise, each with a warning.
/// `None` means dropped.
fn mapping_key(key: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    if let Ok(key) = key.cast::<PyString>() {
        return Ok(Some(lossy(key)));
    }
    if !key.is_truthy()? {
        rustotel_core::diag::warn(
            "opentelemetry.attributes",
            &format!(
                "invalid attribute key `{}`. must be non-empty string. Dropping key from attributes.",
                py_str(key)?
            ),
        );
        return Ok(None);
    }
    rustotel_core::diag::warn(
        "opentelemetry.attributes",
        &format!(
            "Invalid type `{}` for attribute key `{}`, must be a str. Key's `__str__/__repr__` method will be called if it exists, otherwise the key/value pair will be dropped.",
            type_repr(key)?,
            py_str(key)?
        ),
    );
    if has_custom_str(key)? {
        py_str(key).map(Some)
    } else {
        Ok(None)
    }
}

/// `int` (or subclass) -> `Int`, or `BigInt(decimal digits)` outside `i64` (the SDK keeps such
/// values in `span.attributes`; only the OTLP encoder rejects them). An `int` whose decimal
/// form Python refuses to build (the digit limit of `sys.set_int_max_str_digits`) is
/// `Unsupported`.
fn int_value(obj: &Bound<'_, PyAny>) -> Value {
    if let Ok(i) = obj.extract::<i64>() {
        return Value::Int(i);
    }
    obj.py()
        .get_type::<PyInt>()
        .call1((obj,))
        .and_then(|i| i.str())
        .map_or_else(
            |_| {
                Value::Unsupported(Opaque {
                    type_repr: "<class 'int'>".to_owned(),
                    text: None,
                })
            },
            |digits| Value::BigInt(digits.to_string_lossy().into_owned()),
        )
}

/// A scalar attribute value (`None`, `bool`, `int`, `float`, `bytes`, `str` or a subclass).
fn scalar(obj: &Bound<'_, PyAny>) -> Option<Value> {
    if let Ok(s) = obj.cast::<PyString>() {
        return Some(Value::String(lossy(s)));
    }
    if let Ok(b) = obj.cast::<PyBool>() {
        return Some(Value::Bool(b.is_true()));
    }
    if obj.cast::<PyInt>().is_ok() {
        return Some(int_value(obj));
    }
    if let Ok(f) = obj.cast::<PyFloat>() {
        return Some(Value::Double(f.value()));
    }
    obj.cast::<PyBytes>()
        .ok()
        .map(|b| Value::Bytes(b.as_bytes().to_vec()))
}

fn enter(depth: usize) -> PyResult<usize> {
    if depth >= MAX_NESTING {
        return Err(PyRecursionError::new_err(
            "maximum recursion depth exceeded while cleaning an attribute value",
        ));
    }
    Ok(depth + 1)
}

fn sequence(obj: &Bound<'_, PyAny>, depth: usize) -> PyResult<Value> {
    let depth = enter(depth)?;
    let items = if let Ok(list) = obj.cast::<PyList>() {
        list.iter()
            .map(|item| value_at(&item, depth))
            .collect::<PyResult<_>>()?
    } else if let Ok(tuple) = obj.cast::<PyTuple>() {
        tuple
            .iter()
            .map(|item| value_at(&item, depth))
            .collect::<PyResult<_>>()?
    } else {
        obj.try_iter()?
            .map(|item| value_at(&item?, depth))
            .collect::<PyResult<_>>()?
    };
    Ok(Value::Array(items))
}

/// The entries of a mapping, in iteration order, with their keys converted. `reject` decides
/// what a dropped key leaves behind: nothing, or a [`Value::Rejected`] placeholder.
fn entries(obj: &Bound<'_, PyAny>, depth: usize, reject: bool) -> PyResult<Vec<(String, Value)>> {
    let mut out = Vec::new();
    let mut converted = false;
    let mut push = |key: Bound<'_, PyAny>, value: &Bound<'_, PyAny>| -> PyResult<()> {
        match mapping_key(&key)? {
            Some(name) => {
                converted |= !key.is_instance_of::<PyString>();
                out.push((name, value_at(value, depth)?));
            }
            None if reject => out.push((String::new(), Value::Rejected)),
            None => {}
        }
        Ok(())
    };
    if let Ok(dict) = obj.cast::<PyDict>() {
        for (key, value) in dict.iter() {
            push(key, &value)?;
        }
    } else {
        for pair in obj.call_method0("items")?.try_iter()? {
            let (key, value): (Bound<'_, PyAny>, Bound<'_, PyAny>) = pair?.extract()?;
            push(key, &value)?;
        }
    }
    if converted {
        merge_duplicates(&mut out, reject);
    }
    Ok(out)
}

/// Two keys that became the same `str`: like a `dict` assignment the later value replaces the
/// earlier one in its position. At the top level the lost pair is counted as rejected.
fn merge_duplicates(entries: &mut Vec<(String, Value)>, reject: bool) {
    let mut seen: HashMap<String, usize> = HashMap::with_capacity(entries.len());
    let mut merged: Vec<(String, Value)> = Vec::with_capacity(entries.len());
    let mut lost = 0;
    for (key, value) in entries.drain(..) {
        if matches!(value, Value::Rejected) {
            merged.push((key, value));
        } else if let Some(&at) = seen.get(&key) {
            merged[at].1 = value;
            lost += 1;
        } else {
            seen.insert(key.clone(), merged.len());
            merged.push((key, value));
        }
    }
    if reject {
        merged.extend((0..lost).map(|_| (String::new(), Value::Rejected)));
    }
    *entries = merged;
}

fn opaque(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    let text = if has_custom_str(obj)? {
        Some(py_str(obj)?)
    } else {
        None
    };
    Ok(Value::Unsupported(Opaque {
        type_repr: type_repr(obj)?,
        text,
    }))
}

fn value_at(obj: &Bound<'_, PyAny>, depth: usize) -> PyResult<Value> {
    if let Some(v) = scalar(obj) {
        return Ok(v);
    }
    if obj.is_none() {
        return Ok(Value::Null);
    }
    if obj.is_exact_instance_of::<PyList>() || obj.is_exact_instance_of::<PyTuple>() {
        return sequence(obj, depth);
    }
    if obj.is_exact_instance_of::<PyDict>() {
        return Ok(Value::Map(entries(obj, enter(depth)?, false)?));
    }
    let py = obj.py();
    let cache = cache(py)?;
    if obj.is_instance(cache.sequence_abc.bind(py))? {
        return sequence(obj, depth);
    }
    if obj.is_instance(cache.mapping_abc.bind(py))? {
        return Ok(Value::Map(entries(obj, enter(depth)?, false)?));
    }
    opaque(obj)
}

/// One attribute value of the Python API (`AnyValue`).
pub fn py_to_value(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    value_at(obj, 0)
}

/// Any `Mapping` (or `None`) of attributes, in iteration order, with the keys the SDK drops
/// turned into [`Value::Rejected`] entries.
pub fn attrs_from(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<(String, Value)>> {
    let Some(obj) = obj.filter(|o| !o.is_none()) else {
        return Ok(Vec::new());
    };
    entries(obj, 0, true)
}

/// A stored value as its Python form (arrays become tuples, like `BoundedAttributes`).
pub fn value_to_py<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Value::Null | Value::Unsupported(_) | Value::Rejected => py.None().into_bound(py),
        Value::Bool(b) => PyBool::new(py, *b).to_owned().into_any(),
        Value::Int(i) => i.into_pyobject(py)?.into_any(),
        Value::BigInt(digits) => py.get_type::<PyInt>().call1((digits.as_str(),))?,
        Value::Double(f) => PyFloat::new(py, *f).into_any(),
        Value::String(s) => PyString::new(py, s).into_any(),
        Value::Bytes(b) => PyBytes::new(py, b).into_any(),
        Value::Array(items) => {
            let items = items
                .iter()
                .map(|v| value_to_py(py, v))
                .collect::<PyResult<Vec<_>>>()?;
            PyTuple::new(py, items)?.into_any()
        }
        Value::Map(entries) => {
            let dict = PyDict::new(py);
            for (k, v) in entries {
                dict.set_item(k, value_to_py(py, v)?)?;
            }
            dict.into_any()
        }
        // `Value` is `#[non_exhaustive]`: fail loudly rather than drop a kind added later
        other => {
            return Err(PyTypeError::new_err(format!(
                "attribute value {other:?} has no Python form"
            )))
        }
    })
}

pub fn attrs_to_dict<'py, 'a>(
    py: Python<'py>,
    entries: impl Iterator<Item = &'a (String, Value)>,
) -> PyResult<Bound<'py, PyDict>> {
    let dict = PyDict::new(py);
    for (k, v) in entries {
        dict.set_item(k, value_to_py(py, v)?)?;
    }
    Ok(dict)
}
