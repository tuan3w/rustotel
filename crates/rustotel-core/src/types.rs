// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The plain trace data types.
//!
//! Ports `opentelemetry/trace/span.py` (`TraceFlags`, `SpanContext`, `format_*_id`),
//! `trace/status.py` (`Status`, `StatusCode`), `trace/__init__.py` (`SpanKind`, `Link`) and the
//! `Event` class of `sdk/trace/__init__.py` from opentelemetry-python 1.44.0. Ids are plain
//! integers: the Python bindings map out-of-range ints to the invalid id `0`.

use crate::attributes::BoundedAttributes;
use crate::diag;
use crate::tracestate::TraceState;
use std::ops::BitOr;
use std::sync::{Arc, LazyLock};

/// Process-wide empty trace state (`DEFAULT_TRACE_STATE`); the clone is a reference-count bump,
/// not an allocation per root span.
pub fn empty_trace_state() -> Arc<TraceState> {
    static EMPTY: LazyLock<Arc<TraceState>> = LazyLock::new(|| Arc::new(TraceState::default()));
    Arc::clone(&EMPTY)
}

/// A 128-bit trace id; `0` is invalid.
pub type TraceId = u128;
/// A 64-bit span id; `0` is invalid.
pub type SpanId = u64;

const INVALID_TRACE_ID: TraceId = 0;
const INVALID_SPAN_ID: SpanId = 0;

/// The W3C trace-flags byte (`TraceFlags`, an int bitmask in Python).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct TraceFlags(pub u8);

impl TraceFlags {
    /// No flag set (`TraceFlags.DEFAULT`).
    pub const DEFAULT: TraceFlags = TraceFlags(0x00);
    /// The trace is sampled (`TraceFlags.SAMPLED`).
    pub const SAMPLED: TraceFlags = TraceFlags(0x01);
    /// The 56 low bits of the trace id are random (`TraceFlags.RANDOM_TRACE_ID`).
    pub const RANDOM_TRACE_ID: TraceFlags = TraceFlags(0x02);

    /// Whether [`SAMPLED`](Self::SAMPLED) is set.
    pub fn sampled(self) -> bool {
        self.0 & Self::SAMPLED.0 != 0
    }

    /// Whether [`RANDOM_TRACE_ID`](Self::RANDOM_TRACE_ID) is set.
    pub fn random_trace_id(self) -> bool {
        self.0 & Self::RANDOM_TRACE_ID.0 != 0
    }
}

impl BitOr for TraceFlags {
    type Output = TraceFlags;

    fn bitor(self, rhs: TraceFlags) -> TraceFlags {
        TraceFlags(self.0 | rhs.0)
    }
}

/// `SpanKind`. Discriminants equal the Python enum values; the OTLP wire value is
/// `kind as i32 + 1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum SpanKind {
    /// Work internal to an application (the default).
    #[default]
    Internal = 0,
    /// Handling of a remote request.
    Server = 1,
    /// A request to a remote service.
    Client = 2,
    /// Creation of a message later processed asynchronously.
    Producer = 3,
    /// Processing of a message created by a producer.
    Consumer = 4,
}

/// `StatusCode`; discriminants equal the Python enum values and the OTLP wire values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum StatusCode {
    /// No status was set (the default).
    #[default]
    Unset = 0,
    /// Explicitly marked successful; no later status can override it.
    Ok = 1,
    /// The operation failed.
    Error = 2,
}

/// A span's status: a code and, for [`StatusCode::Error`] only, a description.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Status {
    /// The status code.
    pub code: StatusCode,
    /// Human-readable detail; only kept for [`StatusCode::Error`] (see [`Status::new`]).
    pub description: Option<String>,
}

impl Status {
    /// `Status(StatusCode.UNSET)`.
    pub fn unset() -> Self {
        Status::default()
    }

    /// `Status.__init__`: a non-empty description with a code other than `Error` is dropped
    /// after a warning. An empty description is stored as given, silently (`if description:`
    /// is falsy but the SDK still assigns it).
    pub fn new(code: StatusCode, description: Option<&str>) -> Self {
        if code != StatusCode::Error && description.is_some_and(|d| !d.is_empty()) {
            diag::warn(
                "opentelemetry.trace.status",
                "description should only be set when status_code is set to StatusCode.ERROR",
            );
            return Status {
                code,
                description: None,
            };
        }
        Status {
            code,
            description: description.map(str::to_owned),
        }
    }
}

/// `SpanContext`: the identity of a span that crosses process boundaries.
#[derive(Clone, Debug, PartialEq)]
pub struct SpanContext {
    /// Trace the span belongs to.
    pub trace_id: TraceId,
    /// The span itself.
    pub span_id: SpanId,
    /// Whether the context was propagated from another process.
    pub is_remote: bool,
    /// Sampling and randomness flags.
    pub trace_flags: TraceFlags,
    /// Vendor trace state; shared, since almost every context carries the same value.
    pub trace_state: Arc<TraceState>,
}

impl SpanContext {
    /// `SpanContext(trace_id, span_id, is_remote, trace_flags, trace_state)`.
    pub fn new(
        trace_id: TraceId,
        span_id: SpanId,
        is_remote: bool,
        trace_flags: TraceFlags,
        trace_state: Arc<TraceState>,
    ) -> Self {
        SpanContext {
            trace_id,
            span_id,
            is_remote,
            trace_flags,
            trace_state,
        }
    }

    /// `INVALID_SPAN_CONTEXT`.
    pub fn invalid() -> Self {
        SpanContext::new(
            INVALID_TRACE_ID,
            INVALID_SPAN_ID,
            false,
            TraceFlags::DEFAULT,
            empty_trace_state(),
        )
    }

    /// Both ids are non-zero (`is_valid`).
    pub fn is_valid(&self) -> bool {
        self.trace_id != INVALID_TRACE_ID && self.span_id != INVALID_SPAN_ID
    }
}

/// `format_trace_id`: 32 lowercase hex digits.
pub fn format_trace_id(trace_id: TraceId) -> String {
    format!("{trace_id:032x}")
}

/// `format_span_id`: 16 lowercase hex digits.
pub fn format_span_id(span_id: SpanId) -> String {
    format!("{span_id:016x}")
}

/// A timestamped annotation of a span (`sdk.trace.Event`).
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    /// Event name.
    pub name: String,
    /// Unix time in nanoseconds.
    pub timestamp: u64,
    /// Immutable attributes; `attributes.dropped()` is `dropped_attributes`.
    pub attributes: BoundedAttributes,
}

/// A causal link to another span (`trace.Link`).
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    /// Context of the linked span.
    pub context: SpanContext,
    /// Immutable attributes; `attributes.dropped()` is `dropped_attributes`.
    pub attributes: BoundedAttributes,
}

#[cfg(test)]
mod tests {
    use super::*;

    // ported from opentelemetry-api/tests/trace/test_status.py::TestStatus::test_constructor
    #[test]
    fn test_constructor() {
        let status = Status::unset();
        assert_eq!(status.code, StatusCode::Unset);
        assert_eq!(status.description, None);
        let status = Status::new(StatusCode::Error, Some("unavailable"));
        assert_eq!(status.code, StatusCode::Error);
        assert_eq!(status.description.as_deref(), Some("unavailable"));
    }

    // ported from opentelemetry-api/tests/trace/test_status.py::TestStatus::test_description_and_non_error_status
    #[test]
    fn test_description_and_non_error_status() {
        for code in [StatusCode::Ok, StatusCode::Unset] {
            let (status, logs) = diag::capture(|| Status::new(code, Some("status description")));
            assert_eq!(status.code, code);
            assert_eq!(status.description, None);
            assert_eq!(logs.len(), 1);
            assert_eq!(logs[0].logger, "opentelemetry.trace.status");
            assert_eq!(
                logs[0].message,
                "description should only be set when status_code is set to StatusCode.ERROR"
            );
        }
        let status = Status::new(StatusCode::Error, Some("status description"));
        assert_eq!(status.code, StatusCode::Error);
        assert_eq!(status.description.as_deref(), Some("status description"));
        // a falsy description is stored as-is without a warning (`if description:`)
        let (s, logs) = diag::capture(|| Status::new(StatusCode::Ok, Some("")));
        assert_eq!(s.description.as_deref(), Some(""));
        assert!(logs.is_empty());
    }

    // ported from opentelemetry-api/tests/trace/test_span_context.py::TestSpanContext::test_trace_id_validity
    #[test]
    fn test_trace_id_validity() {
        let mk = |trace_id, span_id| {
            SpanContext::new(
                trace_id,
                span_id,
                false,
                TraceFlags::DEFAULT,
                empty_trace_state(),
            )
        };
        assert!(mk(u128::MAX, 1).is_valid());
        assert!(mk(1, 1).is_valid());
        assert!(!mk(0, 1).is_valid());
        // (-1 and 2**128 cannot be expressed: the bindings must map out-of-range ids to 0)
    }

    // ported from opentelemetry-api/tests/trace/test_span_context.py::TestSpanContext::test_span_id_validity
    #[test]
    fn test_span_id_validity() {
        let mk = |trace_id, span_id| {
            SpanContext::new(
                trace_id,
                span_id,
                false,
                TraceFlags::DEFAULT,
                empty_trace_state(),
            )
        };
        assert!(mk(1, u64::MAX).is_valid());
        assert!(mk(1, 1).is_valid());
        assert!(!mk(1, 0).is_valid());
    }

    #[test]
    fn span_context_helpers() {
        assert!(!SpanContext::invalid().is_valid());
        assert_eq!(
            format_trace_id(0xDEADBEEF),
            "000000000000000000000000deadbeef"
        );
        assert_eq!(format_span_id(0xDEADBEF0), "00000000deadbef0");
        assert!(Arc::ptr_eq(&empty_trace_state(), &empty_trace_state()));
    }
}
