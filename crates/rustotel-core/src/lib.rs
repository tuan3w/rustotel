// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `rustotel-core`: a pure-Rust port of the trace pipeline of the `opentelemetry-sdk` for
//! Python (1.44.0).
//!
//! No async runtime and no dependencies: the batch processor runs on one `std::thread`. Every
//! module header names the Python source it ports and its deviations; `PORTING.md` holds the
//! full mapping.
//!
//! | module | ports |
//! |---|---|
//! | [`value`], [`attributes`] | `opentelemetry/attributes/__init__.py`, `sdk/util/__init__.py` (BoundedList) |
//! | [`types`] | `opentelemetry/trace/{span,status,__init__}.py` (SpanContext, TraceFlags, Status, SpanKind) |
//! | [`tracestate`], [`propagation`] | `trace/span.py` TraceState, `trace/propagation/tracecontext.py` |
//! | [`span`], [`tracer`], [`provider`] | `sdk/trace/__init__.py` |
//! | [`limits`] | `SpanLimits` in `sdk/trace/__init__.py` |
//! | [`configurator`] | `sdk/util/_configurator.py`, `_TracerConfig` |
//! | [`sampling`], [`ids`] | `sdk/trace/{sampling,id_generator}.py` |
//! | [`resource`], [`scope`] | `sdk/resources/__init__.py`, `sdk/util/instrumentation.py` |
//! | [`processor`], [`batch`], [`export`] | `sdk/trace/export/__init__.py`, `sdk/_shared_internal/__init__.py` |
//! | [`diag`] | the `logging` calls of the Python SDK (routed to a pluggable handler) |

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod attributes;
pub mod batch;
pub mod configurator;
pub mod diag;
pub mod entropy;
mod env;
mod error;
pub mod export;
mod guard;
pub mod ids;
pub mod limits;
pub mod processor;
pub mod propagation;
pub mod provider;
pub mod resource;
pub mod sampling;
pub mod scope;
pub mod span;
pub mod tracer;
pub mod tracestate;
pub mod types;
pub mod value;

pub use attributes::{BoundedAttributes, BoundedVec};
pub use configurator::{RuleBasedConfigurator, TracerConfig};
pub use env::EnvLookup;
pub use error::ConfigError;
pub use export::{ExportResult, InMemorySpanExporter, SpanExporter};
pub use ids::{IdGenerator, RandomIdGenerator};
pub use limits::SpanLimits;
pub use processor::SpanProcessor;
pub use provider::{TracerProvider, TracerProviderBuilder};
pub use resource::Resource;
pub use sampling::{Decision, Sampler, SamplingParams, SamplingResult};
pub use scope::InstrumentationScope;
pub use span::{EndedSpan, ExceptionInfo, Span, SpanData};
pub use tracer::{SpanBuilder, StartedSpan, Tracer};
pub use tracestate::TraceState;
pub use types::{
    Event, Link, SpanContext, SpanId, SpanKind, Status, StatusCode, TraceFlags, TraceId,
};
pub use value::{Opaque, Value};
