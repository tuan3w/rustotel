// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `Tracer.start_span` of `sdk/trace/__init__.py`.
//!
//! Flow to preserve: an invalid parent makes a root (new trace id from the generator); then the
//! sampler runs; the trace flags are SAMPLED when the decision samples, plus RANDOM_TRACE_ID (a
//! root: the generator's `is_trace_id_random()`, a child: the parent's flag); the span id comes
//! from the generator; the trace state is the sampling result's. A non-recording decision returns
//! a context with the new ids and no span; a recording span runs `on_start` of every processor.

use crate::guard::read;
use crate::provider::ProviderShared;
use crate::resource::Resource;
use crate::sampling::{Decision, SamplingParams};
use crate::scope::InstrumentationScope;
use crate::span::{now_ns, NewSpan, Span};
use crate::types::{empty_trace_state, Link, SpanContext, SpanKind, TraceFlags};
use crate::value::Value;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Arguments of `Tracer.start_span`.
pub struct SpanBuilder<'a> {
    /// Span name; an owned name is moved into the span, a borrowed one is copied.
    pub name: Cow<'a, str>,
    /// The parent span context the host extracted from its context; `None` or invalid starts a
    /// new trace.
    pub parent: Option<&'a SpanContext>,
    /// Span kind.
    pub kind: SpanKind,
    /// Initial attributes, cleaned and bounded by the span.
    pub attributes: Vec<(String, Value)>,
    /// Initial links; invalid ones are dropped.
    pub links: Vec<Link>,
    /// Start time in nanoseconds since the Unix epoch; `None` is now.
    pub start_time: Option<u64>,
    /// Whether [`Span::exit`] records an escaping exception.
    pub record_exception: bool,
    /// Whether [`Span::exit`] sets the ERROR status for an escaping exception.
    pub set_status_on_exception: bool,
}

impl<'a> SpanBuilder<'a> {
    /// The defaults of `start_span(name)`: internal kind, no parent, attributes or links, both
    /// exception flags set.
    pub fn new(name: impl Into<Cow<'a, str>>) -> Self {
        SpanBuilder {
            name: name.into(),
            parent: None,
            kind: SpanKind::Internal,
            attributes: Vec::new(),
            links: Vec::new(),
            start_time: None,
            record_exception: true,
            set_status_on_exception: true,
        }
    }
}

/// The outcome of [`Tracer::start_span`].
pub enum StartedSpan {
    /// A recording span.
    Recording(Span),
    /// `NonRecordingSpan(context)`: nothing is recorded; the context is what to propagate.
    NonRecording(SpanContext),
}

/// How a tracer treats `start_span`.
#[derive(Clone)]
enum TracerMode {
    /// A regular tracer; the flag is `_tracer_config.is_enabled`, shared by every clone of the
    /// tracer and updated by `TracerProvider::set_tracer_configurator`.
    Active(Arc<AtomicBool>),
    /// Handed out by a disabled provider (`NoOpTracer`): never records.
    NoOp,
}

/// `Tracer`: starts spans for one instrumentation scope. Cheap to clone.
#[derive(Clone)]
pub struct Tracer {
    shared: Arc<ProviderShared>,
    scope: Arc<InstrumentationScope>,
    mode: TracerMode,
}

impl Tracer {
    pub(crate) fn active(
        shared: Arc<ProviderShared>,
        scope: Arc<InstrumentationScope>,
        enabled: Arc<AtomicBool>,
    ) -> Self {
        Tracer {
            shared,
            scope,
            mode: TracerMode::Active(enabled),
        }
    }

    pub(crate) fn no_op(shared: Arc<ProviderShared>, scope: Arc<InstrumentationScope>) -> Self {
        Tracer {
            shared,
            scope,
            mode: TracerMode::NoOp,
        }
    }

    /// The instrumentation scope this tracer was requested for.
    pub fn scope(&self) -> &Arc<InstrumentationScope> {
        &self.scope
    }

    /// `Tracer.resource`: the provider's current resource.
    pub fn resource(&self) -> Arc<Resource> {
        Arc::clone(&read(&self.shared.resource))
    }

    /// `Tracer._is_enabled()`. A disabled tracer starts non-recording spans that carry the
    /// parent context.
    pub fn is_enabled(&self) -> bool {
        match &self.mode {
            TracerMode::Active(enabled) => enabled.load(Ordering::Relaxed),
            TracerMode::NoOp => false,
        }
    }

    /// `Tracer.start_span`.
    pub fn start_span(&self, builder: SpanBuilder<'_>) -> StartedSpan {
        match &self.mode {
            TracerMode::NoOp => return StartedSpan::NonRecording(SpanContext::invalid()),
            TracerMode::Active(enabled) if !enabled.load(Ordering::Relaxed) => {
                return StartedSpan::NonRecording(
                    builder.parent.cloned().unwrap_or_else(SpanContext::invalid),
                );
            }
            TracerMode::Active(_) => {}
        }
        let shared = &*self.shared;
        let SpanBuilder {
            name,
            parent: raw_parent,
            kind,
            attributes,
            links,
            start_time,
            record_exception,
            set_status_on_exception,
        } = builder;

        let parent = raw_parent.filter(|p| p.is_valid());
        let trace_id = match parent {
            Some(p) => p.trace_id,
            None => shared.id_generator.generate_trace_id(),
        };

        let sampling = shared.sampler.should_sample(&SamplingParams {
            parent: raw_parent,
            trace_id,
            name: &name,
            kind,
            attributes: &attributes,
            links: &links,
        });

        let trace_flags = self.trace_flags(sampling.decision, parent);
        let span_context = SpanContext::new(
            trace_id,
            shared.id_generator.generate_span_id(),
            false,
            trace_flags,
            sampling.trace_state.unwrap_or_else(empty_trace_state),
        );
        if !sampling.decision.is_recording() {
            return StartedSpan::NonRecording(span_context);
        }

        let mut span = Span::new(
            Arc::clone(&self.shared),
            NewSpan {
                name: name.into_owned(),
                context: span_context,
                parent: parent.cloned(),
                kind,
                start_time: start_time.unwrap_or_else(now_ns),
                attributes: sampling.attributes.unwrap_or(attributes),
                links,
                resource: self.resource(),
                scope: Arc::clone(&self.scope),
                record_exception,
                set_status_on_exception,
            },
        );
        span.run_on_start(raw_parent);
        StartedSpan::Recording(span)
    }

    /// SAMPLED if the decision samples, plus RANDOM_TRACE_ID for a root whose generator draws
    /// random ids or a child of a parent that had it.
    fn trace_flags(&self, decision: Decision, valid_parent: Option<&SpanContext>) -> TraceFlags {
        let sampled = if decision.is_sampled() {
            TraceFlags::SAMPLED
        } else {
            TraceFlags::DEFAULT
        };
        let random_trace_id = match valid_parent {
            None => self.shared.id_generator.is_trace_id_random(),
            Some(p) => p.trace_flags.random_trace_id(),
        };
        if random_trace_id {
            sampled | TraceFlags::RANDOM_TRACE_ID
        } else {
            sampled
        }
    }
}
