// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Value and span-context builders shared by the sampling and trace tests.

use rustotel_core::types::TraceFlags;
use rustotel_core::{SpanContext, TraceState, Value};
use std::sync::Arc;

pub fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

pub fn attrs(items: &[(&str, Value)]) -> Vec<(String, Value)> {
    items
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

pub fn ctx_with(
    trace_id: u128,
    span_id: u64,
    is_remote: bool,
    flags: u8,
    state: TraceState,
) -> SpanContext {
    SpanContext::new(
        trace_id,
        span_id,
        is_remote,
        TraceFlags(flags),
        Arc::new(state),
    )
}
