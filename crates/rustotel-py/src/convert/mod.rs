// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Python <-> core conversion: attribute `value`s, `trace_state`, `span_context` and the
//! `enums` (`SpanKind`, `StatusCode`).

pub mod enums;
pub mod span_context;
pub mod trace_state;
pub mod value;
