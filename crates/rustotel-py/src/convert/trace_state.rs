// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `TraceState` <-> `opentelemetry.trace.TraceState`.

use super::value::lossy;
use crate::cache::cache;
use pyo3::prelude::*;
use pyo3::types::PyString;
use rustotel_core::TraceState;
use std::sync::Arc;

pub fn trace_state_to_py<'py>(py: Python<'py>, state: &TraceState) -> PyResult<Bound<'py, PyAny>> {
    let c = cache(py)?;
    if state.is_empty() {
        return Ok(c.default_trace_state.bind(py).clone());
    }
    let entries: Vec<(&str, &str)> = state
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    c.trace_state.bind(py).call1((entries,))
}

/// A `TraceState`-like object (anything with `items()`), `None` (empty) or, since the API does
/// not type check `SpanContext.trace_state`, a `str` that is parsed as a `tracestate` header.
pub fn trace_state_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Arc<TraceState>> {
    if obj.is_none() {
        return Ok(Arc::default());
    }
    if let Ok(header) = obj.cast::<PyString>() {
        return Ok(Arc::new(TraceState::from_header(&[&lossy(header)])));
    }
    if !obj.hasattr("items")? || obj.len()? == 0 {
        return Ok(Arc::default());
    }
    let entries = obj
        .call_method0("items")?
        .try_iter()?
        .map(|pair| pair?.extract::<(String, String)>())
        .collect::<PyResult<Vec<_>>>()?;
    Ok(Arc::new(TraceState::from_entries(&entries)))
}
