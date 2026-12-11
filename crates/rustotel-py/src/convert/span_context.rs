// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `SpanContext` <-> `opentelemetry.trace.SpanContext`.

use super::trace_state::{trace_state_from_py, trace_state_to_py};
use crate::cache::cache;
use pyo3::prelude::*;
use pyo3::types::PyTuple;
use rustotel_core::{SpanContext, TraceFlags};

pub fn span_context_to_py<'py>(py: Python<'py>, ctx: &SpanContext) -> PyResult<Bound<'py, PyAny>> {
    let c = cache(py)?;
    let flags = c.trace_flags.bind(py).call1((ctx.trace_flags.0,))?;
    let state = trace_state_to_py(py, &ctx.trace_state)?;
    c.span_context
        .bind(py)
        .call1((ctx.trace_id, ctx.span_id, ctx.is_remote, flags, state))
}

/// Reads the tuple layout of `SpanContext`: `(trace_id, span_id, is_remote, trace_flags,
/// trace_state, is_valid)`. `TypeError` when `obj` is not a tuple.
pub fn span_context_from_py(obj: &Bound<'_, PyAny>) -> PyResult<SpanContext> {
    let tuple = obj.cast::<PyTuple>()?;
    let trace_id: u128 = tuple.get_item(0)?.extract()?;
    let span_id: u64 = tuple.get_item(1)?.extract()?;
    let is_remote: bool = tuple.get_item(2)?.extract()?;
    let flags: u32 = tuple.get_item(3)?.extract()?;
    let state = trace_state_from_py(&tuple.get_item(4)?)?;
    // `TraceFlags` is an `int` subclass; the W3C flags byte is its low 8 bits
    Ok(SpanContext::new(
        trace_id,
        span_id,
        is_remote,
        TraceFlags((flags & 0xff) as u8),
        state,
    ))
}
