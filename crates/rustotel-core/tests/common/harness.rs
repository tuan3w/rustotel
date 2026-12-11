// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Provider and span helpers shared by the export and trace tests.

use rustotel_core::limits::{LimitArgs, SpanLimits};
use rustotel_core::sampling;
use rustotel_core::{
    Resource, Span, SpanBuilder, SpanContext, StartedSpan, Tracer, TracerProvider,
};

/// No environment: limits and sampler never read the (process-global) env in tests.
pub fn limits_no_env() -> SpanLimits {
    SpanLimits::resolve(LimitArgs::default(), &|_| None).unwrap()
}

pub fn provider_with(limits: Option<SpanLimits>, resource: Option<Resource>) -> TracerProvider {
    TracerProvider::builder()
        .sampler(sampling::default_on())
        .span_limits(limits.unwrap_or_else(limits_no_env))
        .resource(resource.unwrap_or_else(Resource::empty))
        .build()
        .unwrap()
}

pub fn recording(started: StartedSpan) -> Span {
    match started {
        StartedSpan::Recording(span) => span,
        StartedSpan::NonRecording(ctx) => {
            panic!("expected a recording span, got NonRecording({ctx:?})")
        }
    }
}

pub fn non_recording(started: StartedSpan) -> SpanContext {
    match started {
        StartedSpan::NonRecording(ctx) => ctx,
        StartedSpan::Recording(_) => panic!("expected a NonRecording span"),
    }
}

pub fn start(tracer: &Tracer, name: &str) -> Span {
    recording(tracer.start_span(SpanBuilder::new(name)))
}

pub fn start_child(tracer: &Tracer, name: &str, parent: &SpanContext) -> Span {
    let mut b = SpanBuilder::new(name);
    b.parent = Some(parent);
    recording(tracer.start_span(b))
}
