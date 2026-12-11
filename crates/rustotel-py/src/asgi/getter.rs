// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! `ASGIGetter`: the propagator getter over an ASGI scope (or message) `headers` list.

use super::scope::{decode_header, for_each_header, ScopeError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList};

/// Reads header values out of the `headers` of an ASGI scope or message.
#[pyclass(name = "ASGIGetter", module = "rustotel._native", frozen)]
#[derive(Default)]
pub struct AsgiGetter;

/// Decoded header values whose lower-cased name equals `key.lower()`, in order.
///
/// Non-matching headers are not decoded: only their name is compared. A name that is not ASCII
/// is decoded and lower-cased like Python does.
pub(super) fn header_values<'py>(carrier: &Bound<'py, PyAny>, key: &str) -> PyResult<Vec<String>> {
    let py = carrier.py();
    let headers = match carrier.cast_exact::<PyDict>() {
        Ok(dict) => dict.get_item(intern!(py, "headers"))?,
        Err(_) => Some(carrier.call_method1(intern!(py, "get"), (intern!(py, "headers"),))?),
    };
    let Some(headers) = headers.filter(|h| h.is_truthy().unwrap_or(false)) else {
        return Ok(Vec::new());
    };
    let key = key.to_lowercase();
    let mut found = Vec::new();
    let scanned = for_each_header(&headers, |name, value| {
        let matches = if name.as_bytes().is_ascii() && key.is_ascii() {
            name.as_bytes().eq_ignore_ascii_case(key.as_bytes())
        } else {
            decode_header(&name)?.to_lowercase() == key
        };
        if matches {
            found.push(decode_header(&value)?.into_owned());
        }
        Ok(())
    });
    match scanned {
        Ok(()) => Ok(found),
        Err(super::scope::ScopeError::Python(err)) => Err(err),
        Err(super::scope::ScopeError::Unusual) => Err(pyo3::exceptions::PyTypeError::new_err(
            "ASGI headers must be a list of (name, value) pairs of bytes",
        )),
    }
}

/// The first `content-length` value (undecoded) in the `headers` of an ASGI scope or message. The
/// whole list is checked, and every matching value decoded, like [`header_values`] does. No
/// non-ASCII name lower-cases to `content-length`, so names are compared as bytes.
pub(super) fn first_content_length<'py>(
    carrier: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyBytes>>> {
    let py = carrier.py();
    let headers = match carrier.cast_exact::<PyDict>() {
        Ok(dict) => dict.get_item(intern!(py, "headers"))?,
        Err(_) => Some(carrier.call_method1(intern!(py, "get"), (intern!(py, "headers"),))?),
    };
    let Some(headers) = headers.filter(|h| h.is_truthy().unwrap_or(false)) else {
        return Ok(None);
    };
    let mut first = None;
    let scanned = for_each_header(&headers, |name, value| {
        if name.as_bytes().eq_ignore_ascii_case(b"content-length") {
            decode_header(&value)?;
            first.get_or_insert(value);
        }
        Ok(())
    });
    match scanned {
        Ok(()) => Ok(first),
        Err(ScopeError::Python(err)) => Err(err),
        Err(ScopeError::Unusual) => Err(pyo3::exceptions::PyTypeError::new_err(
            "ASGI headers must be a list of (name, value) pairs of bytes",
        )),
    }
}

#[pymethods]
impl AsgiGetter {
    #[new]
    fn new() -> Self {
        AsgiGetter
    }

    /// The values of the header `key` (case-insensitive), or `None` when there are none.
    fn get<'py>(
        &self,
        carrier: &Bound<'py, PyAny>,
        key: &str,
    ) -> PyResult<Option<Bound<'py, PyList>>> {
        let values = header_values(carrier, key)?;
        if values.is_empty() {
            return Ok(None);
        }
        PyList::new(carrier.py(), values).map(Some)
    }

    /// The names of all headers, decoded.
    fn keys<'py>(&self, carrier: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
        let py = carrier.py();
        let mut names = Vec::new();
        let headers = carrier.call_method1(intern!(py, "get"), (intern!(py, "headers"),))?;
        if headers.is_truthy()? {
            for_each_header(&headers, |name, _| {
                names.push(decode_header(&name)?.into_owned());
                Ok(())
            })
            .map_err(|e| match e {
                super::scope::ScopeError::Python(err) => err,
                super::scope::ScopeError::Unusual => pyo3::exceptions::PyTypeError::new_err(
                    "ASGI headers must be a list of (name, value) pairs of bytes",
                ),
            })?;
        }
        PyList::new(py, names)
    }
}
