// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! OTLP trace protobuf encoder.
//!
//! Ports `exporter/otlp/proto/common/_internal/trace_encoder/__init__.py` and
//! `_internal/__init__.py` (opentelemetry-python 1.45.3) fused with the protobuf serialiser:
//! the output is byte-identical to `encode_spans(spans).SerializePartialToString()`, verified
//! against golden fixtures made by the real Python encoder (`tests/golden/gen_golden.py`).
//! Deviations and per-function mapping: `porting/otlp.md`.
//!
//! Wire rules:
//!
//! * fields are written in field-number order and proto3 scalar defaults (`0`, `""`, empty
//!   bytes) are omitted, but sub-messages Python *sets* are written even when empty (every span
//!   has a `status`, every `KeyValue` a `value`, every `ScopeSpans` a `scope`, every
//!   `ResourceSpans` a `resource`);
//! * `AnyValue` is a oneof: the selected member is written even at its default value, and a
//!   `None` is an empty `AnyValue`;
//! * span `flags` are `HAS_IS_REMOTE` plus `IS_REMOTE` for a remote parent or link, never the
//!   W3C trace flags; the OTLP kind is the Python kind plus one.
//!
//! Output goes into one caller-owned `Vec<u8>`. Length prefixes are reserved with a width
//! guessed from the expected size and back-patched on close (`wire::Prefix`); messages whose
//! size is known up front (scalar `KeyValue`, `Status`, trace state) are written directly.

mod any_value;
mod request;
mod span;
mod wire;

pub use any_value::{encode_any_value, encode_attributes, EncodeError};
pub use request::encode_export_request;
pub use span::encode_span;
