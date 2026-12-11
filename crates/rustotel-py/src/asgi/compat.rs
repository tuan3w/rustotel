// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! `collect_request_attributes`, the module-level function of the ASGI instrumentation.

use super::scope::{Fields, HeaderScan, ScopeError};
use super::start::{attribute_list, with_view};
use super::{capture_all_methods, mode_from};
use crate::convert::value::value_to_py;
use pyo3::prelude::*;
use pyo3::types::PyDict;

/// The HTTP request attributes of an ASGI scope, like the stock function of the same name.
/// A scope the native code does not model is handed to the stock function.
#[pyfunction]
pub(super) fn collect_request_attributes<'py>(
    scope: &Bound<'py, PyAny>,
    mode: &str,
) -> PyResult<Bound<'py, PyDict>> {
    let py = scope.py();
    let parsed = mode_from(mode)?;
    let native = scope
        .cast::<PyDict>()
        .map_err(|_| ScopeError::Unusual)
        .and_then(|scope| {
            let fields = Fields::read(scope)?;
            let scan = HeaderScan::read(fields.headers.as_ref())?;
            with_view(&fields, &scan, |view| {
                Ok(attribute_list(py, view, parsed, capture_all_methods())?)
            })
        });
    match native {
        Ok(attributes) => {
            let dict = PyDict::new(py);
            for (key, value) in &attributes {
                dict.set_item(key, value_to_py(py, value)?)?;
            }
            Ok(dict)
        }
        Err(ScopeError::Python(err)) => Err(err),
        Err(ScopeError::Unusual) => {
            let stock = py
                .import("opentelemetry.instrumentation.asgi")?
                .getattr("collect_request_attributes")?;
            let mode = py
                .import("opentelemetry.instrumentation._semconv")?
                .getattr("_StabilityMode")?
                .call1((mode,))?;
            Ok(stock.call1((scope, mode))?.cast_into()?)
        }
    }
}
