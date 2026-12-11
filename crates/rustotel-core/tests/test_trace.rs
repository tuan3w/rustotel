// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Ports of `opentelemetry-sdk/tests/trace/test_trace.py` (internals level) and
//! `test_implementation.py`. Tests that exercise the Python context API (`use_span`,
//! `start_as_current_span`) or Python object semantics live in the pytest conformance suite;
//! see `porting/core-a.md`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "test code"
)]

#[path = "common/harness.rs"]
mod harness;
#[path = "common/values.rs"]
mod values;

use harness::*;
use rustotel_core::attributes::BoundedAttributes;
use rustotel_core::configurator::{
    default_tracer_configurator, disable_tracer_configurator, rule_based_tracer_configurator,
    scope_name_matches_glob, RuleBasedConfigurator, TracerConfig,
};
use rustotel_core::diag::{self, Level};
use rustotel_core::ids::RandomIdGenerator;
use rustotel_core::limits::{Limit, LimitArgs, SpanLimits};
use rustotel_core::resource::detectors::{set_process_info, ProcessInfo};
use rustotel_core::sampling::{self, Decision, Sampler};
use rustotel_core::types::{Link, SpanKind, Status, StatusCode, TraceFlags};
use rustotel_core::{
    ExceptionInfo, IdGenerator, InstrumentationScope, Opaque, Resource, Span, SpanBuilder,
    SpanContext, SpanData, SpanProcessor, StartedSpan, TraceState, Tracer, TracerProvider, Value,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use values::*;

/// Records every callback in a shared log (`MySpanProcessor` of test_trace.py) and keeps the
/// ended spans.
struct Recorder {
    name: String,
    log: Arc<Mutex<Vec<String>>>,
    ended: Mutex<Vec<Arc<SpanData>>>,
    parents: Mutex<Vec<Option<SpanContext>>>,
    shutdowns: Mutex<usize>,
}

impl Recorder {
    fn new(name: &str, log: &Arc<Mutex<Vec<String>>>) -> Arc<Recorder> {
        Arc::new(Recorder {
            name: name.to_owned(),
            log: log.clone(),
            ended: Mutex::new(Vec::new()),
            parents: Mutex::new(Vec::new()),
            shutdowns: Mutex::new(0),
        })
    }
    fn standalone(name: &str) -> Arc<Recorder> {
        Recorder::new(name, &Arc::new(Mutex::new(Vec::new())))
    }
}

impl SpanProcessor for Recorder {
    fn on_start(&self, span: &mut Span, parent: Option<&SpanContext>) {
        self.log
            .lock()
            .unwrap()
            .push(format!("{}:{}:start", self.name, span.data().name));
        self.parents.lock().unwrap().push(parent.cloned());
    }
    fn on_ending(&self, span: &Span) {
        assert!(!span.is_recording(), "on_ending runs after end_time is set");
        self.log
            .lock()
            .unwrap()
            .push(format!("{}:{}:ending", self.name, span.data().name));
    }
    fn on_end(&self, span: Arc<SpanData>) {
        self.log
            .lock()
            .unwrap()
            .push(format!("{}:{}:end", self.name, span.name));
        self.ended.lock().unwrap().push(span);
    }
    fn shutdown(&self) {
        *self.shutdowns.lock().unwrap() += 1;
    }
}

/// `new_tracer(span_limits=None, resource=None)`.
fn new_tracer_with(limits: Option<SpanLimits>, resource: Option<Resource>) -> Tracer {
    provider_with(limits, resource).tracer(InstrumentationScope::new("test_trace", None, None))
}

fn new_tracer() -> Tracer {
    new_tracer_with(None, None)
}

/// `trace_api.Link(context, attributes)`: raw attributes cleaned without limits.
fn link(context: SpanContext, attributes: &[(&str, Value)]) -> Link {
    Link {
        context,
        attributes: BoundedAttributes::from_items(None, None, attrs(attributes)).frozen(),
    }
}

fn ctx(trace_id: u128, span_id: u64) -> SpanContext {
    SpanContext::new(
        trace_id,
        span_id,
        false,
        TraceFlags::DEFAULT,
        rustotel_core::types::empty_trace_state(),
    )
}

/// `get_span_with_dropped_attributes_events_links()`: 130 attributes, 129 links, 131 events.
fn span_with_dropped_attributes_events_links() -> Arc<SpanData> {
    let attributes: Vec<(String, Value)> = (0..130)
        .map(|i| {
            (
                format!("key{i}"),
                Value::Array(vec![s(&format!("value{i}"))]),
            )
        })
        .collect();
    let links: Vec<Link> = (0..129)
        .map(|_| Link {
            context: SpanContext::invalid(),
            attributes: BoundedAttributes::from_items(None, None, attributes.clone()).frozen(),
        })
        .collect();
    let tracer = new_tracer_with(Some(limits_no_env()), None);
    let mut b = SpanBuilder::new("span");
    b.links = links;
    b.attributes = attributes.clone();
    let mut span = recording(tracer.start_span(b));
    for i in 0..131 {
        span.add_event(format!("event{i}"), attributes.clone(), None);
    }
    span.end(None);
    span.ended_data().unwrap().clone()
}

fn scope(name: &str) -> InstrumentationScope {
    InstrumentationScope::new(name, None, None)
}

fn dummy_error(message: &str) -> ExceptionInfo {
    ExceptionInfo {
        type_name: "tests.trace.test_trace.DummyError".into(),
        short_type_name: "DummyError".into(),
        message: message.into(),
        stacktrace: format!("Traceback (most recent call last):\n  ...\ntests.trace.test_trace.DummyError: {message}\n"),
    }
}

fn builtin_error(name: &str, message: &str) -> ExceptionInfo {
    ExceptionInfo {
        type_name: name.into(),
        short_type_name: name.into(),
        message: message.into(),
        stacktrace: format!("Traceback (most recent call last):\n  ...\n{name}: {message}\n"),
    }
}

fn event_attr<'a>(span: &'a rustotel_core::Span, idx: usize, key: &str) -> &'a Value {
    span.data()
        .events
        .get(idx)
        .unwrap()
        .attributes
        .get(key)
        .unwrap_or_else(|| panic!("no attribute {key}"))
}

// ported from test_trace.py::TestTracer::test_shutdown
#[test]
fn test_shutdown() {
    let provider = provider_with(None, None);
    let p1 = Recorder::standalone("p1");
    let p2 = Recorder::standalone("p2");
    provider.add_span_processor(p1.clone());
    provider.add_span_processor(p2.clone());
    provider.shutdown();
    assert_eq!(*p1.shutdowns.lock().unwrap(), 1);
    assert_eq!(*p2.shutdowns.lock().unwrap(), 1);
}

// ported from test_trace.py::TestTracer::test_get_tracer_sdk
#[test]
fn test_get_tracer_sdk() {
    let provider = provider_with(None, None);
    let tracer = provider.tracer(InstrumentationScope::with_attributes(
        "module_name",
        Some("library_version"),
        Some("schema_url"),
        attrs(&[("key1", s("value1")), ("key2", Value::Int(6))]),
    ));
    let scope = tracer.scope();
    assert_eq!(scope.name, "module_name");
    assert_eq!(scope.version, "library_version");
    assert_eq!(scope.schema_url(), "schema_url");
    assert_eq!(
        scope.attributes,
        attrs(&[("key1", s("value1")), ("key2", Value::Int(6))])
    );
}

// ported from test_trace.py::TestTracer::test_get_tracer_sdk_returns_same_tracer_when_called_with_same_instrumentation_scope
#[test]
fn test_get_tracer_sdk_returns_same_tracer_when_called_with_same_instrumentation_scope() {
    let provider = provider_with(None, None);
    let mk = |attributes| {
        provider.tracer(InstrumentationScope::with_attributes(
            "module_name",
            Some("library_version"),
            Some("schema_url"),
            attributes,
        ))
    };
    let tracer1 = mk(attrs(&[("key1", s("value1")), ("key2", Value::Int(6))]));
    // attribute order and `1 == True`-style equality do not matter (dict equality)
    let tracer2 = mk(attrs(&[("key2", Value::Int(6)), ("key1", s("value1"))]));
    assert!(Arc::ptr_eq(tracer1.scope(), tracer2.scope()));
    // a different attribute value is a different tracer
    let tracer3 = mk(attrs(&[("key1", s("other"))]));
    assert!(!Arc::ptr_eq(tracer1.scope(), tracer3.scope()));
    // `schema_url=None` and `""` are the same scope
    let a = provider.tracer(InstrumentationScope::new("x", Some("1"), None));
    let b = provider.tracer(InstrumentationScope::new("x", Some("1"), Some("")));
    assert!(Arc::ptr_eq(a.scope(), b.scope()));
}

// ported from test_trace.py::TestTracer::test_get_tracer_sdk_sets_default_tracer_config_if_configurator_raises
#[test]
fn test_get_tracer_sdk_sets_default_tracer_config_if_configurator_raises() {
    let provider = TracerProvider::builder()
        .sampler(sampling::default_on())
        .span_limits(limits_no_env())
        .resource(Resource::empty())
        .tracer_configurator(Box::new(|_| Err("ValueError()".to_owned())))
        .build()
        .unwrap();
    let (tracer, logs) = diag::capture(|| {
        provider.tracer(InstrumentationScope::new(
            "module_name",
            Some("library_version"),
            None,
        ))
    });
    assert!(tracer.is_enabled());
    assert!(logs.iter().any(|r| r.level == Level::Error
        && r.message
            .starts_with("Failed to create a Tracer Config for")));
}

// ported from test_trace.py::TestTracer::test_get_tracer_with_sdk_disabled
#[test]
fn test_get_tracer_with_sdk_disabled() {
    let provider = TracerProvider::builder()
        .sampler(sampling::default_on())
        .span_limits(limits_no_env())
        .resource(Resource::empty())
        .disabled(true)
        .build()
        .unwrap();
    assert!(provider.is_disabled());
    let tracer = provider.tracer(scope("anything"));
    // a NoOpTracer: never records, returns INVALID_SPAN's context
    let ctx = non_recording(tracer.start_span(SpanBuilder::new("x")));
    assert!(!ctx.is_valid());
}

// ported from test_trace.py::TestTracer::test_start_span_returns_invalid_span_if_not_enabled
#[test]
fn test_start_span_returns_invalid_span_if_not_enabled() {
    let provider = provider_with(None, None);
    let tracer = provider.tracer(InstrumentationScope::with_attributes(
        "module_name",
        Some("library_version"),
        Some("schema_url"),
        vec![],
    ));
    assert!(tracer.is_enabled());
    provider.set_tracer_configurator(disable_tracer_configurator());
    assert!(!tracer.is_enabled());
    // a disabled tracer returns NonRecordingSpan(parent_span_context)
    let parent = ctx(0xDEADBEEF, 0xDEADBEF0);
    let mut b = SpanBuilder::new("invalid span");
    b.parent = Some(&parent);
    assert_eq!(non_recording(tracer.start_span(b)), parent);
    assert!(!non_recording(tracer.start_span(SpanBuilder::new("invalid span"))).is_valid());
}

// ported from test_trace.py::TestTracerSampling::test_default_sampler
#[test]
fn test_default_sampler() {
    let tracer = new_tracer();
    // the default tracer creates real spans via the default sampler
    let root = start(&tracer, "root span");
    let child = start_child(&tracer, "child span", root.span_context());
    assert!(root.span_context().trace_flags.sampled());
    assert!(child.span_context().trace_flags.sampled());
}

// ported from test_trace.py::TestTracerSampling::test_default_sampler_type
#[test]
fn test_default_sampler_type() {
    let sampler = sampling::from_env_or_default_with(&|_| None);
    assert_eq!(
        sampler.description(),
        "ParentBased{root:AlwaysOnSampler,remoteParentSampled:AlwaysOnSampler,remoteParentNotSampled:AlwaysOffSampler,localParentSampled:AlwaysOnSampler,localParentNotSampled:AlwaysOffSampler}"
    );
}

// ported from test_trace.py::TestTracerSampling::test_sampler_no_sampling
#[test]
fn test_sampler_no_sampling() {
    let provider = TracerProvider::builder()
        .sampler(sampling::always_off())
        .span_limits(limits_no_env())
        .resource(Resource::empty())
        .build()
        .unwrap();
    let tracer = provider.tracer(scope("test_trace"));
    // no-op spans if the sampler decides not to sample
    let root = non_recording(tracer.start_span(SpanBuilder::new("root span")));
    let mut b = SpanBuilder::new("child span");
    b.parent = Some(&root);
    let child = non_recording(tracer.start_span(b));
    assert!(root.is_valid());
    assert!(!root.trace_flags.sampled());
    assert!(!child.trace_flags.sampled());
    assert_eq!(child.trace_id, root.trace_id);
}

// ported from test_trace.py::TestTracerSampling::test_sampler_with_env
#[test]
fn test_sampler_with_env() {
    let sampler = sampling::from_env_or_default_with(&|k| {
        (k == "OTEL_TRACES_SAMPLER").then(|| "always_off".to_owned())
    });
    assert_eq!(sampler.description(), "AlwaysOffSampler");
    let provider = TracerProvider::builder()
        .sampler(sampler)
        .span_limits(limits_no_env())
        .resource(Resource::empty())
        .build()
        .unwrap();
    let root = provider
        .tracer(scope("x"))
        .start_span(SpanBuilder::new("root span"));
    assert!(matches!(root, StartedSpan::NonRecording(_)));
}

// ported from test_trace.py::TestTracerSampling::test_ratio_sampler_with_env
#[test]
fn test_ratio_sampler_with_env() {
    let env = |k: &str| match k {
        "OTEL_TRACES_SAMPLER" => Some("parentbased_traceidratio".to_owned()),
        "OTEL_TRACES_SAMPLER_ARG" => Some("0.25".to_owned()),
        _ => None,
    };
    let sampler = sampling::from_env_or_default_with(&env);
    assert!(sampler
        .description()
        .starts_with("ParentBased{root:TraceIdRatioBased{0.25},"));
}

// ported from test_trace.py::TestSpanCreation::test_start_span_invalid_spancontext
#[test]
fn test_start_span_invalid_spancontext() {
    let tracer = new_tracer();
    let invalid = SpanContext::invalid();
    let mut b = SpanBuilder::new("root");
    b.parent = Some(&invalid);
    let new_span = recording(tracer.start_span(b));
    assert!(new_span.span_context().is_valid());
    assert!(new_span.data().parent.is_none());
}

// ported from test_trace.py::TestSpanCreation::test_instrumentation_info
#[test]
fn test_instrumentation_info() {
    let provider = provider_with(None, None);
    let schema_url = "https://opentelemetry.io/schemas/1.3.0";
    let tracer1 = provider.tracer(scope("instr1"));
    let tracer2 = provider.tracer(InstrumentationScope::new(
        "instr2",
        Some("1.3b3"),
        Some(schema_url),
    ));
    let span1 = start(&tracer1, "s1");
    let span2 = start(&tracer2, "s2");
    assert_eq!(
        *span1.data().scope,
        InstrumentationScope::new("instr1", Some(""), None)
    );
    assert_eq!(
        *span2.data().scope,
        InstrumentationScope::new("instr2", Some("1.3b3"), Some(schema_url))
    );
    assert_eq!(span2.data().scope.schema_url(), schema_url);
    assert_eq!(span2.data().scope.version, "1.3b3");
    assert_eq!(span2.data().scope.name, "instr2");
}

// ported from test_trace.py::TestSpanCreation::test_invalid_instrumentation_info
#[test]
fn test_invalid_instrumentation_info() {
    let provider = provider_with(None, None);
    let (tracer1, logs) = diag::capture(|| provider.tracer(scope("")));
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].level, Level::Error);
    assert_eq!(logs[0].logger, "opentelemetry.sdk.trace");
    assert_eq!(
        logs[0].message,
        "get_tracer called with missing module name."
    );
    let span1 = start(&tracer1, "foo");
    assert!(span1.is_recording());
    assert_eq!(tracer1.scope().schema_url(), "");
    assert_eq!(tracer1.scope().version, "");
    assert_eq!(tracer1.scope().name, "");
    // the empty-name tracer is cached like any other
    let tracer2 = provider.tracer(scope(""));
    assert!(Arc::ptr_eq(tracer1.scope(), tracer2.scope()));
}

// ported from test_trace.py::TestSpanCreation::test_span_processor_for_source
#[test]
fn test_span_processor_for_source() {
    // every tracer of a provider (and every span) shares the provider's processor list
    let provider = provider_with(None, None);
    let log = Arc::new(Mutex::new(Vec::new()));
    let p = Recorder::new("SP", &log);
    provider.add_span_processor(p.clone());
    for name in ["instr1", "instr2"] {
        let tracer = provider.tracer(scope(name));
        let mut span = start(&tracer, "s");
        span.end(None);
    }
    assert_eq!(p.ended.lock().unwrap().len(), 2);
}

// ported from test_trace.py::TestSpanCreation::test_start_span_implicit
#[test]
fn test_start_span_implicit() {
    let tracer = new_tracer();
    let mut root = start(&tracer, "root");
    assert!(root.data().start_time > 0);
    assert!(root.data().end_time.is_none());
    assert_eq!(root.data().kind, SpanKind::Internal);

    let root_context = root.span_context().clone();
    let mut b = SpanBuilder::new("child");
    b.parent = Some(&root_context);
    b.kind = SpanKind::Client;
    let mut child = recording(tracer.start_span(b));
    assert_eq!(child.data().parent.as_ref(), Some(&root_context));
    assert_eq!(child.data().kind, SpanKind::Client);
    assert!(child.data().start_time > 0);
    assert!(child.data().end_time.is_none());

    // the child inherits the parent's trace id/state/flags and gets a new span id
    let child_context = child.span_context();
    assert_eq!(root_context.trace_id, child_context.trace_id);
    assert_ne!(root_context.span_id, child_context.span_id);
    assert_eq!(root_context.trace_state, child_context.trace_state);
    assert_eq!(root_context.trace_flags, child_context.trace_flags);

    child.exit(None);
    assert!(child.data().end_time.is_some());
    root.exit(None);
    assert!(root.data().end_time.is_some());
}

// ported from test_trace.py::TestSpanCreation::test_start_span_explicit
#[test]
fn test_start_span_explicit() {
    let tracer = new_tracer();
    let other_parent = SpanContext::new(
        0xDEADBEEF,
        0xDEADBEF0,
        false,
        TraceFlags::SAMPLED,
        rustotel_core::types::empty_trace_state(),
    );
    let root = start(&tracer, "root");
    assert!(root.data().start_time > 0);
    assert!(root.data().end_time.is_none());

    let mut child = start_child(&tracer, "stepchild", &other_parent);
    // the child's parent is the one passed in, not "the current span"
    assert_ne!(child.data().parent.as_ref(), Some(root.span_context()));
    assert_eq!(child.data().parent.as_ref(), Some(&other_parent));
    assert!(child.data().start_time > 0);
    assert!(child.data().end_time.is_none());
    let child_context = child.span_context().clone();
    assert_eq!(other_parent.trace_id, child_context.trace_id);
    assert_ne!(other_parent.span_id, child_context.span_id);
    assert_eq!(other_parent.trace_state, child_context.trace_state);
    assert!(other_parent.trace_flags.sampled());
    child.end(None);
    assert!(child.data().end_time.is_some());
}

// ported from test_trace.py::TestSpanCreation::test_start_span_preserves_parent_random_trace_id_flag
#[test]
fn test_start_span_preserves_parent_random_trace_id_flag() {
    let tracer = new_tracer();
    for parent_trace_flags in [
        TraceFlags::SAMPLED,
        TraceFlags(TraceFlags::SAMPLED.0 | TraceFlags::RANDOM_TRACE_ID.0),
    ] {
        let parent = SpanContext::new(
            0xDEADBEEF,
            0xDEADBEF0,
            true,
            parent_trace_flags,
            rustotel_core::types::empty_trace_state(),
        );
        let child = start_child(&tracer, "child", &parent);
        assert_eq!(
            parent_trace_flags.random_trace_id(),
            child.span_context().trace_flags.random_trace_id()
        );
        assert!(child.span_context().trace_flags.sampled());
    }
}

// the RANDOM_TRACE_ID flag of a root span follows `id_generator.is_trace_id_random()`
// (`sdk/trace/__init__.py:1171-1182`); traceparent flags of a default root therefore read 03
#[test]
fn root_span_random_trace_id_flag_follows_generator() {
    struct NonRandom;
    impl IdGenerator for NonRandom {
        fn generate_span_id(&self) -> u64 {
            7
        }
        fn generate_trace_id(&self) -> u128 {
            9
        }
    }
    let default_root = start(&new_tracer(), "r");
    assert_eq!(default_root.span_context().trace_flags, TraceFlags(0x03));

    let provider = TracerProvider::builder()
        .sampler(sampling::default_on())
        .span_limits(limits_no_env())
        .resource(Resource::empty())
        .id_generator(Arc::new(NonRandom))
        .build()
        .unwrap();
    let root = start(&provider.tracer(scope("x")), "r");
    assert_eq!(root.span_context().trace_flags, TraceFlags::SAMPLED);
    assert_eq!(root.span_context().trace_id, 9);
    assert_eq!(root.span_context().span_id, 7);
    // dropped root: no SAMPLED, still RANDOM for the default generator
    let off = TracerProvider::builder()
        .sampler(sampling::always_off())
        .span_limits(limits_no_env())
        .resource(Resource::empty())
        .build()
        .unwrap();
    let ctx = non_recording(off.tracer(scope("x")).start_span(SpanBuilder::new("r")));
    assert_eq!(ctx.trace_flags, TraceFlags::RANDOM_TRACE_ID);
}

// ported from test_trace.py::TestSpanCreation::test_explicit_span_resource
#[test]
fn test_explicit_span_resource() {
    let resource = Resource::empty();
    let provider = provider_with(None, Some(resource));
    let tracer = provider.tracer(scope("x"));
    let span = start(&tracer, "root");
    assert!(Arc::ptr_eq(&span.data().resource, &provider.resource()));
    assert_eq!(*span.data().resource, Resource::empty());
}

// ported from test_trace.py::TestSpanCreation::test_update_resource
#[test]
fn test_update_resource() {
    let initial_resource = Resource::new(attrs(&[("one", s("one")), ("two", s("old"))]), None);
    let updating_resource = Resource::new(attrs(&[("two", s("new")), ("three", s("three"))]), None);
    let provider = provider_with(None, Some(initial_resource.clone()));
    let tracer = provider.tracer(scope("test_trace"));
    let other_tracer = provider.tracer(scope("other"));
    let mut original_span = start(&tracer, "original");

    provider.update_resource(&updating_resource);

    let expected = Resource::new(
        attrs(&[("one", s("one")), ("two", s("new")), ("three", s("three"))]),
        None,
    );
    assert_eq!(*provider.resource(), expected);
    assert!(Arc::ptr_eq(&tracer.resource(), &provider.resource()));
    assert!(Arc::ptr_eq(&other_tracer.resource(), &provider.resource()));
    assert_eq!(*original_span.data().resource, initial_resource);

    let updated_span = start(&tracer, "updated");
    assert!(Arc::ptr_eq(
        &updated_span.data().resource,
        &provider.resource()
    ));

    let updated_tracer = provider.tracer(scope("new"));
    assert!(Arc::ptr_eq(
        &updated_tracer.resource(),
        &provider.resource()
    ));
    let new_span = start(&updated_tracer, "new");
    assert!(Arc::ptr_eq(&new_span.data().resource, &provider.resource()));
    original_span.end(None);
}

// ported from test_trace.py::TestSpanCreation::test_default_span_resource
#[test]
fn test_default_span_resource() {
    // default resource: `Resource.create({})` (env detectors); `patch("sys.executable", ...)`
    set_process_info(ProcessInfo {
        executable: "/usr/bin/python3".into(),
        ..ProcessInfo::from_std()
    });
    let provider = TracerProvider::builder()
        .sampler(sampling::default_on())
        .span_limits(limits_no_env())
        .build()
        .unwrap();
    let span = start(&provider.tracer(scope("x")), "root");
    let attrs = span.data().resource.attributes();
    assert_eq!(
        attrs.get("service.name"),
        Some(&s("unknown_service:python3"))
    );
    assert_eq!(attrs.get("telemetry.sdk.language"), Some(&s("python")));
    assert_eq!(attrs.get("telemetry.sdk.name"), Some(&s("opentelemetry")));
    assert!(attrs.get("telemetry.sdk.version").is_some());
}

// ported from test_trace.py::TestSpanCreation::test_span_context_remote_flag
#[test]
fn test_span_context_remote_flag() {
    let span = start(&new_tracer(), "foo");
    assert!(!span.span_context().is_remote);
}

// ported from test_trace.py::TestSpanCreation::test_surplus_span_links
#[test]
fn test_surplus_span_links() {
    let max_links = limits_no_env().max_links.unwrap();
    let tracer = new_tracer();
    let mut b = SpanBuilder::new("span");
    b.links = (0..16 + max_links as u64)
        .map(|idx| link(ctx(0x1, idx + 1), &[]))
        .collect();
    let root = recording(tracer.start_span(b));
    assert_eq!(root.data().links.len(), max_links);
    assert_eq!(root.data().dropped_links(), 16);
}

// ported from test_trace.py::TestSpanCreation::test_surplus_span_attributes
#[test]
fn test_surplus_span_attributes() {
    let max_attrs = limits_no_env().max_span_attributes.unwrap();
    let tracer = new_tracer();
    let mut b = SpanBuilder::new("span");
    b.attributes = (0..16 + max_attrs)
        .map(|i| (i.to_string(), Value::Int(i as i64)))
        .collect();
    let root = recording(tracer.start_span(b));
    assert_eq!(root.data().attributes.len(), max_attrs);
    assert_eq!(root.data().dropped_attributes(), 16);
}

// ported from test_implementation.py::TestTracerImplementation::test_tracer
#[test]
fn test_tracer() {
    let provider = provider_with(None, None);
    let tracer = provider.tracer(scope("test_implementation"));
    let mut span = start(&tracer, "test");
    assert_ne!(*span.span_context(), SpanContext::invalid());
    assert!(span.span_context().is_valid());
    assert!(span.is_recording());
    let parent = span.span_context().clone();
    let mut span2 = start_child(&tracer, "test2", &parent);
    assert_ne!(*span2.span_context(), SpanContext::invalid());
    assert!(span2.is_recording());
    span2.exit(None);
    span.exit(None);
}

// ported from test_trace.py::TestReadableSpan::test_event_dropped_attributes
#[test]
fn test_event_dropped_attributes() {
    let event1 = rustotel_core::Event {
        name: "foo1".into(),
        timestamp: 1,
        attributes: rustotel_core::BoundedAttributes::from_items(
            Some(0),
            None,
            attrs(&[("bar1", s("baz1"))]),
        )
        .frozen(),
    };
    assert_eq!(event1.attributes.dropped(), 1);
    let event2 = rustotel_core::Event {
        name: "foo2".into(),
        timestamp: 1,
        attributes: rustotel_core::BoundedAttributes::from_items(
            None,
            None,
            attrs(&[("bar2", s("baz2"))]),
        )
        .frozen(),
    };
    assert_eq!(event2.attributes.dropped(), 0);
}

// ported from test_trace.py::TestReadableSpan::test_link_dropped_attributes
#[test]
fn test_link_dropped_attributes() {
    let link1 = rustotel_core::Link {
        context: SpanContext::invalid(),
        attributes: rustotel_core::BoundedAttributes::from_items(
            Some(0),
            None,
            attrs(&[("bar1", s("baz1"))]),
        )
        .frozen(),
    };
    assert_eq!(link1.attributes.dropped(), 1);
    assert_eq!(
        link(SpanContext::invalid(), &[("bar2", s("baz2"))])
            .attributes
            .dropped(),
        0
    );
}

// ported from test_trace.py::TestReadableSpan::test_deepcopy
#[test]
fn test_deepcopy() {
    let tracer = new_tracer();
    let mut b = SpanBuilder::new("test-span");
    b.attributes = attrs(&[("key1", s("value1")), ("key2", Value::Int(42))]);
    b.links = vec![link(SpanContext::invalid(), &[("lkey", s("lvalue"))])];
    let mut span = recording(tracer.start_span(b));
    span.add_event("event1", attrs(&[("ekey", s("evalue"))]), None);
    span.add_event("event2", attrs(&[("ekey2", s("evalue2"))]), None);
    span.set_status(Status::new(StatusCode::Ok, None));
    span.end(None);

    let original = span.ended_data().unwrap().clone();
    let mut copy = (*original).clone();
    assert_eq!(copy.name, original.name);
    assert_eq!(copy.status.code, original.status.code);
    assert_eq!(copy.context.trace_id, original.context.trace_id);
    assert_eq!(copy.context.span_id, original.context.span_id);
    assert_eq!(copy.attributes, original.attributes);
    assert_eq!(copy.events.len(), original.events.len());
    assert_eq!(
        copy.events.get(0).unwrap().name,
        original.events.get(0).unwrap().name
    );
    assert_eq!(
        copy.events.get(0).unwrap().attributes,
        original.events.get(0).unwrap().attributes
    );
    assert_eq!(copy.links.len(), original.links.len());
    assert_eq!(
        copy.links.get(0).unwrap().attributes,
        original.links.get(0).unwrap().attributes
    );
    // the copy is independent (frozen attributes of the original cannot change either way)
    assert!(copy.attributes.set("key1", s("mutated")).is_err());
    assert_eq!(original.attributes.get("key1"), Some(&s("value1")));
}

#[allow(
    clippy::approx_constant,
    reason = "the upstream fixture value, not an approximation of PI"
)]
const PI_FIXTURE: f64 = 3.14;

// ported from test_trace.py::TestSpan::test_attributes
#[test]
fn test_attributes() {
    let tracer = new_tracer();
    let mut root = start(&tracer, "root");
    root.set_attributes(attrs(&[
        ("http.request.method", s("GET")),
        ("url.full", s("https://example.com:779/path/12/?q=d#123")),
    ]));
    root.set_attribute("http.response.status_code", Value::Int(200));
    root.set_attribute("http.status_text", s("OK"));
    root.set_attribute("misc.pi", Value::Double(PI_FIXTURE));
    root.set_attribute("mapping-key", Value::Map(vec![("key".into(), s("value"))]));
    root.set_attribute(
        "array-key",
        Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
    );
    root.set_attribute(
        "complex-key",
        Value::Array(vec![
            Value::Map(vec![("key1".into(), s("value1"))]),
            Value::Map(vec![("key2".into(), Value::Int(42))]),
            s("key3"),
            Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
        ]),
    );
    // setting an attribute with the same key as an existing one overwrites its value
    root.set_attribute("attr-key", s("attr-value1"));
    root.set_attribute("attr-key", s("attr-value2"));
    root.set_attribute("empty-list", Value::Array(vec![]));
    root.set_attribute(
        "list-of-bools",
        Value::Array(vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(false),
        ]),
    );
    root.set_attribute(
        "list-of-numerics",
        Value::Array(vec![Value::Int(123), Value::Int(314), Value::Int(0)]),
    );

    let a = &root.data().attributes;
    assert_eq!(a.len(), 12);
    assert_eq!(a.get("http.request.method"), Some(&s("GET")));
    assert_eq!(
        a.get("url.full"),
        Some(&s("https://example.com:779/path/12/?q=d#123"))
    );
    assert_eq!(a.get("http.response.status_code"), Some(&Value::Int(200)));
    assert_eq!(a.get("http.status_text"), Some(&s("OK")));
    assert_eq!(a.get("misc.pi"), Some(&Value::Double(PI_FIXTURE)));
    assert_eq!(a.get("attr-key"), Some(&s("attr-value2")));
    assert_eq!(a.get("empty-list"), Some(&Value::Array(vec![])));
    assert_eq!(
        a.get("list-of-bools"),
        Some(&Value::Array(vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(false)
        ]))
    );
    assert_eq!(
        a.get("list-of-numerics"),
        Some(&Value::Array(vec![
            Value::Int(123),
            Value::Int(314),
            Value::Int(0)
        ]))
    );
    // (the "mutate the original list afterwards" checks are Rust ownership: the value was moved in)

    let mut b = SpanBuilder::new("root2");
    b.attributes = attrs(&[
        ("attr-key", s("val")),
        ("attr-key2", s("val2")),
        ("attr-in-both", s("span-attr")),
    ]);
    let root = recording(tracer.start_span(b));
    let a = &root.data().attributes;
    assert_eq!(a.len(), 3);
    assert_eq!(a.get("attr-key"), Some(&s("val")));
    assert_eq!(a.get("attr-key2"), Some(&s("val2")));
    assert_eq!(a.get("attr-in-both"), Some(&s("span-attr")));
}

// ported from test_trace.py::TestSpan::test_invalid_attribute_values
#[test]
fn test_invalid_attribute_values() {
    let tracer = new_tracer();
    let mut root = start(&tracer, "root");
    let ((), logs) = diag::capture(|| {
        root.set_attributes(attrs(&[
            ("correct-value", s("foo")),
            (
                "bad-type",
                Value::Unsupported(Opaque {
                    type_repr: "<class 'NoStrNoRepr'>".to_owned(),
                    text: None,
                }),
            ),
        ]))
    });
    assert!(
        logs.iter().any(|r| r.level == Level::Warning),
        "expected a warning"
    );
    assert_eq!(root.data().attributes.len(), 2);
    assert_eq!(root.data().attributes.get("correct-value"), Some(&s("foo")));
    assert_eq!(root.data().attributes.get("bad-type"), Some(&Value::Null));
}

// ported from test_trace.py::TestSpan::test_byte_type_attribute_value
#[test]
fn test_byte_type_attribute_value() {
    let tracer = new_tracer();
    let mut root = start(&tracer, "root");
    root.set_attribute(
        "valid-byte-type-attribute",
        Value::Bytes(b"valid byte".to_vec()),
    );
    assert_eq!(
        root.data().attributes.get("valid-byte-type-attribute"),
        Some(&Value::Bytes(b"valid byte".to_vec()))
    );
}

// ported from test_trace.py::TestSpan::test_sampling_attributes
#[test]
fn test_sampling_attributes() {
    struct AddsAttributes;
    impl Sampler for AddsAttributes {
        fn should_sample(
            &self,
            p: &rustotel_core::SamplingParams<'_>,
        ) -> rustotel_core::SamplingResult {
            // like StaticSampler(RECORD_AND_SAMPLE): the passed attributes are the result's
            rustotel_core::SamplingResult {
                decision: Decision::RecordAndSample,
                attributes: Some(p.attributes.to_vec()),
                trace_state: None,
            }
        }
        fn description(&self) -> String {
            "AddsAttributes".into()
        }
    }
    let provider = TracerProvider::builder()
        .sampler(Arc::new(AddsAttributes))
        .span_limits(limits_no_env())
        .resource(Resource::empty())
        .build()
        .unwrap();
    let tracer = provider.tracer(scope("x"));
    let mut b = SpanBuilder::new("root2");
    b.attributes = attrs(&[
        ("sampler-attr", s("sample-val")),
        ("attr-in-both", s("decision-attr")),
    ]);
    let root = recording(tracer.start_span(b));
    assert_eq!(root.data().attributes.len(), 2);
    assert_eq!(
        root.data().attributes.get("sampler-attr"),
        Some(&s("sample-val"))
    );
    assert_eq!(
        root.data().attributes.get("attr-in-both"),
        Some(&s("decision-attr"))
    );
    assert!(root.span_context().trace_flags.sampled());

    // a sampler replacing the attributes wins over the ones passed to start_span
    struct Replaces;
    impl Sampler for Replaces {
        fn should_sample(
            &self,
            _: &rustotel_core::SamplingParams<'_>,
        ) -> rustotel_core::SamplingResult {
            rustotel_core::SamplingResult {
                decision: Decision::RecordOnly,
                attributes: Some(vec![("from.sampler".into(), Value::Bool(true))]),
                trace_state: None,
            }
        }
        fn description(&self) -> String {
            "Replaces".into()
        }
    }
    let provider = TracerProvider::builder()
        .sampler(Arc::new(Replaces))
        .span_limits(limits_no_env())
        .resource(Resource::empty())
        .build()
        .unwrap();
    let mut b = SpanBuilder::new("r");
    b.attributes = attrs(&[("passed", Value::Int(1))]);
    let span = recording(provider.tracer(scope("x")).start_span(b));
    assert_eq!(
        span.data().attributes.entries(),
        &[("from.sampler".to_owned(), Value::Bool(true))]
    );
    // RECORD_ONLY: recording but not sampled
    assert!(!span.span_context().trace_flags.sampled());
}

// ported from test_trace.py::TestSpan::test_events
#[test]
fn test_events() {
    let tracer = new_tracer();
    let mut root = start(&tracer, "root");
    // only event name
    root.add_event("event0", vec![], None);
    // event name and attributes
    root.add_event(
        "event1",
        attrs(&[
            ("name", s("pluto")),
            (
                "some_bools",
                Value::Array(vec![Value::Bool(true), Value::Bool(false)]),
            ),
        ]),
        None,
    );
    // event name, attributes and timestamp
    let now = rustotel_core::span::now_ns();
    root.add_event(
        "event2",
        attrs(&[("name", Value::Array(vec![s("birthday")]))]),
        Some(now),
    );
    root.add_event(
        "event3",
        attrs(&[("name", Value::Array(vec![s("original_contents")]))]),
        None,
    );

    let events = &root.data().events;
    assert_eq!(events.len(), 4);
    assert_eq!(events.get(0).unwrap().name, "event0");
    assert!(events.get(0).unwrap().attributes.is_empty());
    assert_eq!(events.get(1).unwrap().name, "event1");
    assert_eq!(
        events.get(1).unwrap().attributes,
        rustotel_core::BoundedAttributes::from_items(
            None,
            None,
            attrs(&[
                ("name", s("pluto")),
                (
                    "some_bools",
                    Value::Array(vec![Value::Bool(true), Value::Bool(false)])
                )
            ]),
        )
        .frozen()
    );
    assert_eq!(events.get(2).unwrap().name, "event2");
    assert_eq!(
        events.get(2).unwrap().attributes.get("name"),
        Some(&Value::Array(vec![s("birthday")]))
    );
    assert_eq!(events.get(2).unwrap().timestamp, now);
    assert!(
        events.get(0).unwrap().timestamp > 0,
        "timestamp defaults to now"
    );
    assert_eq!(
        events.get(3).unwrap().attributes.get("name"),
        Some(&Value::Array(vec![s("original_contents")]))
    );
}

// ported from test_trace.py::TestSpan::test_event_attributes_are_immutable
#[test]
fn test_event_attributes_are_immutable() {
    let tracer = new_tracer();
    let mut root = start(&tracer, "root");
    root.add_event(
        "event0",
        attrs(&[("name", Value::Array(vec![s("birthday")]))]),
        None,
    );
    let mut event = root.data().events.get(0).unwrap().clone();
    assert!(event.attributes.is_immutable());
    assert!(event.attributes.set("name", s("hello")).is_err());
}

// ported from test_trace.py::TestSpan::test_setting_event_attributes
#[test]
fn test_setting_event_attributes() {
    let tracer = new_tracer();
    let mut root = start(&tracer, "root");
    let ((), logs) = diag::capture(|| {
        root.add_event(
            "event0",
            attrs(&[
                ("attr1", Value::Bool(true)),
                ("attr2", Value::Array(vec![s("hi"), Value::Bool(false)])),
            ]),
            None,
        );
        root.add_event("event0", attrs(&[("attr1", Value::Map(vec![]))]), None);
        root.add_event(
            "event0",
            attrs(&[(
                "attr1",
                Value::Array(vec![Value::Array(vec![Value::Bool(true)])]),
            )]),
            None,
        );
        root.add_event(
            "event0",
            attrs(&[
                ("attr1", Value::Array(vec![Value::Map(vec![])])),
                ("attr2", Value::Array(vec![Value::Int(1), Value::Int(2)])),
            ]),
            None,
        );
    });
    assert!(logs.is_empty());
    let events = &root.data().events;
    assert_eq!(events.len(), 4);
    assert_eq!(
        events.get(0).unwrap().attributes.entries(),
        &[
            ("attr1".to_owned(), Value::Bool(true)),
            (
                "attr2".to_owned(),
                Value::Array(vec![s("hi"), Value::Bool(false)])
            )
        ]
    );
    assert_eq!(
        events.get(1).unwrap().attributes.entries(),
        &[("attr1".to_owned(), Value::Map(vec![]))]
    );
    assert_eq!(
        events.get(2).unwrap().attributes.entries(),
        &[(
            "attr1".to_owned(),
            Value::Array(vec![Value::Array(vec![Value::Bool(true)])])
        )]
    );
    assert_eq!(
        events.get(3).unwrap().attributes.entries(),
        &[
            ("attr1".to_owned(), Value::Array(vec![Value::Map(vec![])])),
            (
                "attr2".to_owned(),
                Value::Array(vec![Value::Int(1), Value::Int(2)])
            )
        ]
    );
}

// ported from test_trace.py::TestSpan::test_links
#[test]
fn test_links() {
    let id_generator = RandomIdGenerator;
    let other_context1 = ctx(
        id_generator.generate_trace_id(),
        id_generator.generate_span_id(),
    );
    let other_context2 = ctx(
        id_generator.generate_trace_id(),
        id_generator.generate_span_id(),
    );
    let mut b = SpanBuilder::new("root");
    b.links = vec![
        link(other_context1.clone(), &[]),
        link(other_context2.clone(), &[("name", s("neighbor"))]),
    ];
    let root = recording(new_tracer().start_span(b));
    let links = &root.data().links;
    assert_eq!(links.len(), 2);
    assert_eq!(
        links.get(0).unwrap().context.trace_id,
        other_context1.trace_id
    );
    assert_eq!(
        links.get(0).unwrap().context.span_id,
        other_context1.span_id
    );
    assert_eq!(links.get(0).unwrap().attributes.len(), 0);
    assert_eq!(
        links.get(1).unwrap().context.trace_id,
        other_context2.trace_id
    );
    assert_eq!(
        links.get(1).unwrap().context.span_id,
        other_context2.span_id
    );
    assert_eq!(
        links.get(1).unwrap().attributes.entries(),
        &[("name".to_owned(), s("neighbor"))]
    );
    let mut attrs1 = links.get(1).unwrap().attributes.clone();
    assert!(attrs1.set("name", s("new_neighbour")).is_err());
}

// ported from test_trace.py::TestSpan::test_add_link
#[test]
fn test_add_link() {
    let id_generator = RandomIdGenerator;
    let other_context = ctx(
        id_generator.generate_trace_id(),
        id_generator.generate_span_id(),
    );
    let mut root = start(&new_tracer(), "root");
    root.add_link(other_context.clone(), attrs(&[("name", s("neighbor"))]));
    let links = &root.data().links;
    assert_eq!(links.len(), 1);
    assert_eq!(
        links.get(0).unwrap().context.trace_id,
        other_context.trace_id
    );
    assert_eq!(links.get(0).unwrap().context.span_id, other_context.span_id);
    assert_eq!(
        links.get(0).unwrap().attributes.entries(),
        &[("name".to_owned(), s("neighbor"))]
    );
    assert!(links.get(0).unwrap().attributes.is_immutable());
}

// ported from test_trace.py::TestSpan::test_add_link_with_invalid_span_context
#[test]
fn test_add_link_with_invalid_span_context() {
    let tracer = new_tracer();
    let mut root = start(&tracer, "root");
    root.add_link(SpanContext::invalid(), vec![]);
    // (`add_link(None)` has no Rust equivalent)
    assert_eq!(root.data().links.len(), 0);

    let mut b = SpanBuilder::new("root");
    b.links = vec![link(SpanContext::invalid(), &[])];
    let root = recording(tracer.start_span(b));
    assert_eq!(root.data().links.len(), 0);
}

// ported from test_trace.py::TestSpan::test_add_link_with_invalid_span_context_with_attributes
#[test]
fn test_add_link_with_invalid_span_context_with_attributes() {
    let tracer = new_tracer();
    let invalid_context = SpanContext::invalid();
    let mut root = start(&tracer, "root");
    root.add_link(invalid_context.clone(), vec![]);
    root.add_link(invalid_context.clone(), attrs(&[("name", s("neighbor"))]));
    assert_eq!(root.data().links.len(), 1);
    assert_eq!(
        root.data().links.get(0).unwrap().attributes.entries(),
        &[("name".to_owned(), s("neighbor"))]
    );

    let mut b = SpanBuilder::new("root");
    b.links = vec![
        link(invalid_context.clone(), &[("name", s("neighbor"))]),
        link(invalid_context, &[]),
    ];
    let root = recording(tracer.start_span(b));
    assert_eq!(root.data().links.len(), 1);
}

// `_is_valid_link` sees the ORIGINAL attributes argument: an invalid-context link whose attributes are
// all rejected is still kept (Python: the raw dict is truthy)
#[test]
fn invalid_link_with_only_rejected_attributes_is_kept() {
    let tracer = new_tracer();
    let rejected = &[("bad", Value::Rejected)];
    let (mut root, _) = diag::capture(|| start(&tracer, "root"));
    let ((), _) = diag::capture(|| root.add_link(SpanContext::invalid(), attrs(rejected)));
    assert_eq!(root.data().links.len(), 1);
    assert!(root.data().links.get(0).unwrap().attributes.is_empty());

    let mut b = SpanBuilder::new("root");
    b.links = vec![
        link(SpanContext::invalid(), rejected),
        link(SpanContext::invalid(), &[]),
    ];
    let (root, _) = diag::capture(|| recording(tracer.start_span(b)));
    assert_eq!(root.data().links.len(), 1);
}

// ported from test_trace.py::TestSpan::test_add_link_with_invalid_span_context_with_tracestate
#[test]
fn test_add_link_with_invalid_span_context_with_tracestate() {
    let tracer = new_tracer();
    let invalid_context = SpanContext::new(
        0,
        0,
        false,
        TraceFlags::DEFAULT,
        Arc::new(TraceState::from_header(&["foo=bar"])),
    );
    let mut root = start(&tracer, "root");
    root.add_link(invalid_context.clone(), vec![]);
    root.add_link(SpanContext::invalid(), vec![]);
    assert_eq!(root.data().links.len(), 1);
    assert_eq!(
        root.data()
            .links
            .get(0)
            .unwrap()
            .context
            .trace_state
            .get("foo"),
        Some("bar")
    );

    let mut b = SpanBuilder::new("root");
    b.links = vec![
        link(invalid_context, &[]),
        link(SpanContext::invalid(), &[]),
    ];
    let root = recording(tracer.start_span(b));
    assert_eq!(root.data().links.len(), 1);
}

// ported from test_trace.py::TestSpan::test_update_name
#[test]
fn test_update_name() {
    let mut root = start(&new_tracer(), "root");
    root.update_name("toor");
    assert_eq!(root.data().name, "toor");
}

// ported from test_trace.py::TestSpan::test_start_span
#[test]
fn test_start_span() {
    // (start-twice / end-a-not-started cannot happen: a Rust span is always started by the tracer)
    let span = start(&new_tracer(), "name");
    assert_eq!(span.data().status.code, StatusCode::Unset);
    let mut span = span;
    span.set_status(Status::new(StatusCode::Error, Some("Test description")));
    assert_eq!(span.data().status.code, StatusCode::Error);
    assert_eq!(
        span.data().status.description.as_deref(),
        Some("Test description")
    );
}

// ported from test_trace.py::TestSpan::test_start_accepts_context
#[test]
fn test_start_accepts_context() {
    let provider = provider_with(None, None);
    let p = Recorder::standalone("SP");
    provider.add_span_processor(p.clone());
    let tracer = provider.tracer(scope("x"));
    let parent = ctx_with(0xDEADBEEF, 0xDEADBEF0, false, 1, TraceState::default());
    let mut span = start_child(&tracer, "name", &parent);
    assert_eq!(p.parents.lock().unwrap().as_slice(), &[Some(parent)]);
    span.end(None);
}

// ported from test_trace.py::TestSpan::test_span_override_start_and_end_time
#[test]
fn test_span_override_start_and_end_time() {
    let tracer = new_tracer();
    let mut b = SpanBuilder::new("name");
    b.start_time = Some(123);
    let mut span = recording(tracer.start_span(b));
    assert_eq!(span.data().start_time, 123);
    span.end(Some(456));
    assert_eq!(span.data().end_time, Some(456));
    // `start_time=0` is a value, not "now"
    let mut b = SpanBuilder::new("zero");
    b.start_time = Some(0);
    assert_eq!(recording(tracer.start_span(b)).data().start_time, 0);
}

// ported from test_trace.py::TestSpan::test_span_set_status
#[test]
fn test_span_set_status() {
    let tracer = new_tracer();
    let mut span1 = start(&tracer, "span1");
    span1.set_status(Status::new(StatusCode::Error, None));
    assert_eq!(span1.data().status.code, StatusCode::Error);
    assert_eq!(span1.data().status.description, None);

    let mut span2 = start(&tracer, "span2");
    span2.set_status(Status::new(StatusCode::Error, Some("desc")));
    assert_eq!(span2.data().status.code, StatusCode::Error);
    assert_eq!(span2.data().status.description.as_deref(), Some("desc"));

    let mut span3 = start(&tracer, "span3");
    span3.set_status_code(StatusCode::Error, None);
    assert_eq!(span3.data().status.code, StatusCode::Error);
    assert_eq!(span3.data().status.description, None);

    let mut span4 = start(&tracer, "span4");
    span4.set_status_code(StatusCode::Error, Some("span4 desc"));
    assert_eq!(span4.data().status.code, StatusCode::Error);
    assert_eq!(
        span4.data().status.description.as_deref(),
        Some("span4 desc")
    );

    let mut span5 = start(&tracer, "span5");
    let ((), logs) = diag::capture(|| {
        span5.set_status_ignoring_description(
            Status::new(StatusCode::Error, Some("desc")),
            "ignored",
        )
    });
    assert_eq!(logs.len(), 1);
    assert_eq!(
        logs[0].message,
        "Description ignored ignored. Use either `Status` or `(StatusCode, Description)`"
    );
    assert_eq!(span5.data().status.code, StatusCode::Error);
    assert_eq!(span5.data().status.description.as_deref(), Some("desc"));
}

// ported from test_trace.py::TestSpan::test_ended_span
#[test]
fn test_ended_span() {
    let mut root = start(&new_tracer(), "root");
    assert_eq!(root.data().attributes.len(), 0);
    assert_eq!(root.data().events.len(), 0);
    assert_eq!(root.data().links.len(), 0);

    root.end(None);
    let end_time0 = root.data().end_time;
    assert!(end_time0.is_some());

    let expect_warning = |logs: Vec<diag::Record>, message: &str| {
        assert_eq!(logs.len(), 1, "{message}");
        assert_eq!(logs[0].level, Level::Warning);
        assert_eq!(logs[0].logger, "opentelemetry.sdk.trace");
        assert_eq!(logs[0].message, message);
    };
    let ((), logs) = diag::capture(|| root.end(None));
    expect_warning(logs, "Calling end() on an ended span.");
    assert_eq!(end_time0, root.data().end_time);

    let ((), logs) = diag::capture(|| root.set_attribute("http.request.method", s("GET")));
    expect_warning(logs, "Setting attribute on ended span.");
    let ((), logs) = diag::capture(|| root.set_attributes(attrs(&[("a", s("b"))])));
    expect_warning(logs, "Setting attribute on ended span.");
    assert_eq!(root.data().attributes.len(), 0);

    let ((), logs) = diag::capture(|| root.add_event("event1", vec![], None));
    expect_warning(logs, "Tried calling _add_event on an ended span.");
    assert_eq!(root.data().events.len(), 0);

    let ((), logs) = diag::capture(|| root.add_link(ctx(1, 2), vec![]));
    expect_warning(logs, "Tried calling _add_link on an ended span.");
    assert_eq!(root.data().links.len(), 0);

    let ((), logs) = diag::capture(|| root.update_name("xxx"));
    expect_warning(logs, "Tried calling update_name on an ended span.");
    assert_eq!(root.data().name, "root");

    let ((), logs) =
        diag::capture(|| root.set_status(Status::new(StatusCode::Error, Some("Test description"))));
    expect_warning(logs, "Tried calling set_status on an ended span.");
    assert_eq!(root.data().status.code, StatusCode::Unset);

    let ((), logs) =
        diag::capture(|| root.record_exception(&dummy_error("x"), vec![], None, false));
    expect_warning(logs, "Tried calling _add_event on an ended span.");
}

// ported from test_trace.py::TestSpan::test_error_status
#[test]
fn test_error_status() {
    let mut root = start(&new_tracer(), "root");
    root.exit(Some(&builtin_error("AssertionError", "unknown")));
    assert_eq!(root.data().status.code, StatusCode::Error);
    assert_eq!(
        root.data().status.description.as_deref(),
        Some("AssertionError: unknown")
    );
    assert!(root.data().end_time.is_some());
}

// ported from test_trace.py::TestSpan::test_status_cannot_override_ok
#[test]
fn test_status_cannot_override_ok() {
    let mut root = start(&new_tracer(), "root");
    root.set_status(Status::new(StatusCode::Ok, None));
    root.exit(Some(&builtin_error("AssertionError", "unknown")));
    assert_eq!(root.data().status.code, StatusCode::Ok);
    assert_eq!(root.data().status.description, None);
}

// ported from test_trace.py::TestSpan::test_status_cannot_set_unset
#[test]
fn test_status_cannot_set_unset() {
    let mut root = start(&new_tracer(), "root");
    root.exit(Some(&builtin_error("AssertionError", "unknown")));
    let ((), logs) = diag::capture(|| root.set_status(Status::new(StatusCode::Unset, None)));
    assert_eq!(logs.len(), 1, "set_status on an ended span warns");
    assert_eq!(root.data().status.code, StatusCode::Error);
    assert_eq!(
        root.data().status.description.as_deref(),
        Some("AssertionError: unknown")
    );
    // while recording, an UNSET status is silently ignored
    let mut live = start(&new_tracer(), "live");
    live.set_status(Status::new(StatusCode::Error, None));
    live.set_status(Status::new(StatusCode::Unset, None));
    live.set_status_code(StatusCode::Unset, None);
    assert_eq!(live.data().status.code, StatusCode::Error);
}

// ported from test_trace.py::TestSpan::test_last_status_wins
#[test]
fn test_last_status_wins() {
    let mut root = start(&new_tracer(), "root");
    root.set_status(Status::new(StatusCode::Error, Some("first")));
    root.set_status(Status::new(StatusCode::Error, Some("second")));
    assert_eq!(root.data().status.description.as_deref(), Some("second"));
    root.set_status(Status::new(StatusCode::Ok, None));
    assert_eq!(root.data().status.code, StatusCode::Ok);
    assert_eq!(root.data().status.description, None);
    // OK is final
    root.set_status(Status::new(StatusCode::Error, Some("late")));
    assert_eq!(root.data().status.code, StatusCode::Ok);
}

// ported from test_trace.py::TestSpan::test_record_exception_fqn
#[test]
fn test_record_exception_fqn() {
    let mut span = start(&new_tracer(), "name");
    span.record_exception(&dummy_error("error"), vec![], None, false);
    assert_eq!(span.data().events.get(0).unwrap().name, "exception");
    assert_eq!(event_attr(&span, 0, "exception.message"), &s("error"));
    assert_eq!(
        event_attr(&span, 0, "exception.type"),
        &s("tests.trace.test_trace.DummyError")
    );
    match event_attr(&span, 0, "exception.stacktrace") {
        Value::String(st) => assert!(st.contains("DummyError: error")),
        other => panic!("{other:?}"),
    }
}

// ported from test_trace.py::TestSpan::test_record_exception
#[test]
fn test_record_exception() {
    let mut span = start(&new_tracer(), "name");
    span.record_exception(&builtin_error("ValueError", "invalid"), vec![], None, false);
    assert_eq!(span.data().events.get(0).unwrap().name, "exception");
    assert_eq!(event_attr(&span, 0, "exception.message"), &s("invalid"));
    assert_eq!(event_attr(&span, 0, "exception.type"), &s("ValueError"));
    assert!(
        matches!(event_attr(&span, 0, "exception.stacktrace"), Value::String(st) if st.contains("ValueError: invalid"))
    );
    // the SDK's attribute order
    let keys: Vec<&str> = span
        .data()
        .events
        .get(0)
        .unwrap()
        .attributes
        .iter()
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(
        keys,
        [
            "exception.type",
            "exception.message",
            "exception.stacktrace",
            "exception.escaped"
        ]
    );
}

// ported from test_trace.py::TestSpan::test_record_exception_with_attributes
#[test]
fn test_record_exception_with_attributes() {
    let mut span = start(&new_tracer(), "name");
    span.record_exception(
        &builtin_error("RuntimeError", "error"),
        attrs(&[("has_additional_attributes", Value::Bool(true))]),
        None,
        false,
    );
    assert_eq!(event_attr(&span, 0, "exception.message"), &s("error"));
    assert_eq!(event_attr(&span, 0, "exception.type"), &s("RuntimeError"));
    assert_eq!(event_attr(&span, 0, "exception.escaped"), &s("False"));
    assert!(
        matches!(event_attr(&span, 0, "exception.stacktrace"), Value::String(st) if st.contains("RuntimeError: error"))
    );
    assert_eq!(
        event_attr(&span, 0, "has_additional_attributes"),
        &Value::Bool(true)
    );
    // `dict.update` semantics: an explicit attribute overrides in place
    let mut span = start(&new_tracer(), "name");
    span.record_exception(
        &builtin_error("RuntimeError", "error"),
        attrs(&[("exception.escaped", s("custom")), ("z", Value::Int(1))]),
        None,
        false,
    );
    let keys: Vec<&str> = span
        .data()
        .events
        .get(0)
        .unwrap()
        .attributes
        .iter()
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(
        keys,
        [
            "exception.type",
            "exception.message",
            "exception.stacktrace",
            "exception.escaped",
            "z"
        ]
    );
    assert_eq!(event_attr(&span, 0, "exception.escaped"), &s("custom"));
}

// ported from test_trace.py::TestSpan::test_record_exception_escaped
#[test]
fn test_record_exception_escaped() {
    let mut span = start(&new_tracer(), "name");
    span.record_exception(&builtin_error("RuntimeError", "error"), vec![], None, true);
    assert_eq!(event_attr(&span, 0, "exception.escaped"), &s("True"));
    assert_eq!(event_attr(&span, 0, "exception.type"), &s("RuntimeError"));
}

// ported from test_trace.py::TestSpan::test_record_exception_with_timestamp
#[test]
fn test_record_exception_with_timestamp() {
    let mut span = start(&new_tracer(), "name");
    span.record_exception(
        &builtin_error("RuntimeError", "error"),
        vec![],
        Some(1604238587112021089),
        false,
    );
    assert_eq!(
        span.data().events.get(0).unwrap().timestamp,
        1604238587112021089
    );
    assert_eq!(event_attr(&span, 0, "exception.message"), &s("error"));
}

// ported from test_trace.py::TestSpan::test_record_exception_with_attributes_and_timestamp
#[test]
fn test_record_exception_with_attributes_and_timestamp() {
    let mut span = start(&new_tracer(), "name");
    span.record_exception(
        &builtin_error("RuntimeError", "error"),
        attrs(&[("has_additional_attributes", Value::Bool(true))]),
        Some(1604238587112021089),
        false,
    );
    assert_eq!(
        event_attr(&span, 0, "has_additional_attributes"),
        &Value::Bool(true)
    );
    assert_eq!(
        span.data().events.get(0).unwrap().timestamp,
        1604238587112021089
    );
}

// ported from test_trace.py::TestSpan::test_record_exception_context_manager
#[test]
fn test_record_exception_context_manager() {
    let tracer = new_tracer();
    let mut span = start(&tracer, "span");
    span.exit(Some(&builtin_error("RuntimeError", "example error")));
    assert_eq!(span.data().events.len(), 1);
    let event = span.data().events.get(0).unwrap();
    assert_eq!(event.name, "exception");
    assert_eq!(
        event.attributes.get("exception.type"),
        Some(&s("RuntimeError"))
    );
    assert_eq!(
        event.attributes.get("exception.message"),
        Some(&s("example error"))
    );
    assert_eq!(event.attributes.get("exception.escaped"), Some(&s("True")));

    let mut b = SpanBuilder::new("span");
    b.record_exception = false;
    let mut span = recording(tracer.start_span(b));
    span.exit(Some(&builtin_error("RuntimeError", "example error")));
    assert_eq!(span.data().events.len(), 0);
    // set_status_on_exception is independent
    assert_eq!(span.data().status.code, StatusCode::Error);
}

// ported from test_trace.py::TestSpan::test_record_exception_out_of_scope
#[test]
fn test_record_exception_out_of_scope() {
    let mut span = start(&new_tracer(), "name");
    span.record_exception(&builtin_error("ValueError", "invalid"), vec![], None, false);
    assert_eq!(event_attr(&span, 0, "exception.message"), &s("invalid"));
    assert_eq!(event_attr(&span, 0, "exception.type"), &s("ValueError"));
}

fn run_nested(tracer: &rustotel_core::Tracer, on_start: &mut dyn FnMut(&str)) {
    // with start_as_current_span("foo"): with ...("bar"): with ...("baz"): pass
    let mut outer = start(tracer, "foo");
    on_start("foo");
    let outer_ctx = outer.span_context().clone();
    let mut bar = start_child(tracer, "bar", &outer_ctx);
    on_start("bar");
    let bar_ctx = bar.span_context().clone();
    let mut innermost = start_child(tracer, "baz", &bar_ctx);
    on_start("baz");
    innermost.exit(None);
    bar.exit(None);
    outer.exit(None);
}

// ported from test_trace.py::TestSpanProcessor::test_span_processor
#[test]
fn test_span_processor() {
    let provider = provider_with(None, None);
    let tracer = provider.tracer(scope("test_trace"));
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let sp1 = Recorder::new("SP1", &log);
    let sp2 = Recorder::new("SP2", &log);

    // processors created but not added yet: nothing is recorded
    run_nested(&tracer, &mut |_| {});
    assert!(log.lock().unwrap().is_empty());

    provider.add_span_processor(sp1.clone());
    run_nested(&tracer, &mut |_| {});
    let expected: Vec<String> = [
        "SP1:foo:start",
        "SP1:bar:start",
        "SP1:baz:start",
        "SP1:baz:ending",
        "SP1:baz:end",
        "SP1:bar:ending",
        "SP1:bar:end",
        "SP1:foo:ending",
        "SP1:foo:end",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(*log.lock().unwrap(), expected);

    log.lock().unwrap().clear();
    provider.add_span_processor(sp2.clone());
    run_nested(&tracer, &mut |_| {});
    let expected: Vec<String> = [
        "SP1:foo:start",
        "SP2:foo:start",
        "SP1:bar:start",
        "SP2:bar:start",
        "SP1:baz:start",
        "SP2:baz:start",
        "SP1:baz:ending",
        "SP2:baz:ending",
        "SP1:baz:end",
        "SP2:baz:end",
        "SP1:bar:ending",
        "SP2:bar:ending",
        "SP1:bar:end",
        "SP2:bar:end",
        "SP1:foo:ending",
        "SP2:foo:ending",
        "SP1:foo:end",
        "SP2:foo:end",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(*log.lock().unwrap(), expected);
}

// ported from test_trace.py::TestSpanProcessor::test_add_span_processor_after_span_creation
#[test]
fn test_add_span_processor_after_span_creation() {
    let provider = provider_with(None, None);
    let tracer = provider.tracer(scope("test_trace"));
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let sp = Recorder::new("SP1", &log);

    let mut outer = start(&tracer, "foo");
    let outer_ctx = outer.span_context().clone();
    let mut bar = start_child(&tracer, "bar", &outer_ctx);
    let bar_ctx = bar.span_context().clone();
    let mut innermost = start_child(&tracer, "baz", &bar_ctx);
    // add the span processor after the spans have been created
    provider.add_span_processor(sp.clone());
    innermost.exit(None);
    bar.exit(None);
    outer.exit(None);
    let expected: Vec<String> = [
        "SP1:baz:ending",
        "SP1:baz:end",
        "SP1:bar:ending",
        "SP1:bar:end",
        "SP1:foo:ending",
        "SP1:foo:end",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(*log.lock().unwrap(), expected);
}

// `end()` hands every processor the same frozen `Arc<SpanData>` that `ended_data()` returns
#[test]
fn end_shares_one_arc_with_the_processors() {
    let provider = provider_with(None, None);
    let p1 = Recorder::standalone("a");
    let p2 = Recorder::standalone("b");
    provider.add_span_processor(p1.clone());
    provider.add_span_processor(p2.clone());
    let mut span = start(&provider.tracer(scope("x")), "s");
    assert!(span.ended_data().is_none());
    span.set_attribute("k", Value::Int(1));
    span.end(Some(99));
    let ended = span.ended_data().unwrap();
    assert!(Arc::ptr_eq(ended, &p1.ended.lock().unwrap()[0]));
    assert!(Arc::ptr_eq(ended, &p2.ended.lock().unwrap()[0]));
    assert!(ended.attributes.is_immutable());
    assert_eq!(ended.end_time, Some(99));
}

// `force_flush`: sequential, one shared deadline (SynchronousMultiSpanProcessor.force_flush)
#[test]
fn force_flush_is_sequential_with_a_shared_deadline() {
    struct Slow {
        sleep: Duration,
        seen: Mutex<Vec<Duration>>,
        result: bool,
    }
    impl SpanProcessor for Slow {
        fn on_end(&self, _: Arc<rustotel_core::SpanData>) {}
        fn force_flush(&self, timeout: Duration) -> bool {
            self.seen.lock().unwrap().push(timeout);
            std::thread::sleep(self.sleep);
            self.result
        }
    }
    let mk = |sleep_ms, result| {
        Arc::new(Slow {
            sleep: Duration::from_millis(sleep_ms),
            seen: Mutex::new(vec![]),
            result,
        })
    };
    let provider = provider_with(None, None);
    assert!(
        provider.force_flush(Duration::from_millis(0)),
        "no processors: True even with a zero timeout"
    );
    let a = mk(120, true);
    let b = mk(0, true);
    let c = mk(0, false);
    provider.add_span_processor(a.clone());
    provider.add_span_processor(b.clone());
    provider.add_span_processor(c.clone());
    // `a` eats the whole budget: `b` is skipped and the result is False
    assert!(!provider.force_flush(Duration::from_millis(100)));
    assert_eq!(a.seen.lock().unwrap().len(), 1);
    assert!(a.seen.lock().unwrap()[0] <= Duration::from_millis(100));
    assert!(b.seen.lock().unwrap().is_empty() && c.seen.lock().unwrap().is_empty());

    // plenty of time: every processor is called; a False answer makes the result False
    let provider = provider_with(None, None);
    let (x, y) = (mk(0, true), mk(0, false));
    let z = mk(0, true);
    provider.add_span_processor(x.clone());
    provider.add_span_processor(y.clone());
    provider.add_span_processor(z.clone());
    assert!(!provider.force_flush(Duration::from_secs(5)));
    assert_eq!(
        z.seen.lock().unwrap().len(),
        1,
        "later processors still run after a False"
    );
    let first = x.seen.lock().unwrap()[0];
    assert!(first <= Duration::from_secs(5) && first > Duration::from_millis(4000));

    let provider = provider_with(None, None);
    provider.add_span_processor(mk(0, true));
    assert!(provider.force_flush(Duration::from_secs(1)));
}

const LONG_VAL_LEN: usize = 1000;

fn long_val() -> String {
    "v".repeat(LONG_VAL_LEN)
}

fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |k| {
        pairs
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| (*v).to_owned())
    }
}

fn limits_from_env(pairs: &'static [(&'static str, &'static str)]) -> SpanLimits {
    SpanLimits::resolve(LimitArgs::default(), &env_of(pairs)).unwrap()
}

fn assert_attr_length(value: &Value, max_len: Option<usize>) {
    if let Value::String(v) = value {
        let expected = match max_len {
            Some(n) => long_val().chars().take(n).collect::<String>(),
            None => long_val(),
        };
        assert_eq!(*v, expected);
    }
}

fn check_span_limits(
    tracer: &rustotel_core::Tracer,
    max_attrs: usize,
    max_events: usize,
    max_links: usize,
    max_attr_len: Option<usize>,
    max_span_attr_len: Option<usize>,
) {
    let id_generator = RandomIdGenerator;
    let mut b = SpanBuilder::new("root");
    b.links = (0..100)
        .map(|_| {
            link(
                ctx(
                    id_generator.generate_trace_id(),
                    id_generator.generate_span_id(),
                ),
                &[("k", s(&long_val()))],
            )
        })
        .collect();
    b.attributes = (0..100)
        .map(|idx| (format!("init_attribute_{idx}"), s(&long_val())))
        .collect();
    let mut root = recording(tracer.start_span(b));
    assert_eq!(root.data().links.len(), max_links);
    assert_eq!(root.data().attributes.len(), max_attrs);
    for idx in 0..100 {
        root.set_attribute(&format!("my_str_attribute_{idx}"), s(&long_val()));
        root.set_attribute(
            &format!("my_byte_attribute_{idx}"),
            Value::Bytes(long_val().into_bytes()),
        );
        root.set_attribute(
            &format!("my_int_attribute_{idx}"),
            Value::Bytes(long_val().into_bytes()),
        );
        root.add_event(
            format!("my_event_{idx}"),
            attrs(&[("k", s(&long_val()))]),
            None,
        );
    }
    assert_eq!(root.data().attributes.len(), max_attrs);
    assert_eq!(root.data().events.len(), max_events);
    for link in root.data().links.iter() {
        for (_, v) in link.attributes.iter() {
            assert_attr_length(v, max_attr_len);
        }
    }
    for event in root.data().events.iter() {
        for (_, v) in event.attributes.iter() {
            assert_attr_length(v, max_attr_len);
        }
    }
    for (_, v) in root.data().attributes.iter() {
        assert_attr_length(v, max_span_attr_len);
    }
}

fn check_span_no_limits(tracer: &rustotel_core::Tracer) {
    let num_links =
        128 + 1 + (rustotel_core::ids::RandomIdGenerator.generate_span_id() % 100) as usize;
    let id_generator = RandomIdGenerator;
    let mut b = SpanBuilder::new("root");
    b.links = (0..num_links)
        .map(|_| {
            link(
                ctx(
                    id_generator.generate_trace_id(),
                    id_generator.generate_span_id(),
                ),
                &[],
            )
        })
        .collect();
    assert_eq!(
        recording(tracer.start_span(b)).data().links.len(),
        num_links
    );

    let num_events = 128 + 1 + (id_generator.generate_span_id() % 100) as usize;
    let mut root = start(tracer, "root");
    for idx in 0..num_events {
        root.add_event(
            format!("my_event_{idx}"),
            attrs(&[("k", s(&long_val()))]),
            None,
        );
    }
    assert_eq!(root.data().events.len(), num_events);

    let num_attributes = 128 + 1 + (id_generator.generate_span_id() % 100) as usize;
    let mut root = start(tracer, "root");
    for idx in 0..num_attributes {
        root.set_attribute(&format!("my_attribute_{idx}"), s(&long_val()));
    }
    assert_eq!(root.data().attributes.len(), num_attributes);
    for (_, v) in root.data().attributes.iter() {
        assert_eq!(*v, s(&long_val()));
    }
}

fn tracer_with(limits: SpanLimits) -> rustotel_core::Tracer {
    new_tracer_with(Some(limits), None)
}

// ported from test_trace.py::TestSpanLimits::test_limits_defaults
#[test]
fn test_limits_defaults() {
    let limits = limits_no_env();
    assert_eq!(limits.max_attributes, Some(128));
    assert_eq!(limits.max_span_attributes, Some(128));
    assert_eq!(limits.max_event_attributes, Some(128));
    assert_eq!(limits.max_link_attributes, Some(128));
    assert_eq!(limits.max_events, Some(128));
    assert_eq!(limits.max_links, Some(128));
    assert_eq!(limits.max_attribute_length, None);
    assert_eq!(limits.max_span_attribute_length, None);
}

// ported from test_trace.py::TestSpanLimits::test_limits_attribute_length_limits_code
#[test]
fn test_limits_attribute_length_limits_code() {
    let mk = |global: Option<Limit>, span: Option<Limit>| {
        SpanLimits::resolve(
            LimitArgs {
                max_attribute_length: global,
                max_span_attribute_length: span,
                ..LimitArgs::default()
            },
            &|_| None,
        )
        .unwrap()
    };
    // global limit unset while the span limit is set
    let limits = mk(None, Some(Limit::Value(22)));
    assert_eq!(limits.max_attribute_length, None);
    assert_eq!(limits.max_span_attribute_length, Some(22));
    // span limit falls back to the global limit when no value is provided
    let limits = mk(Some(Limit::Value(22)), None);
    assert_eq!(limits.max_attribute_length, Some(22));
    assert_eq!(limits.max_span_attribute_length, Some(22));
    // global and span limits set to different values
    let limits = mk(Some(Limit::Value(22)), Some(Limit::Value(33)));
    assert_eq!(limits.max_attribute_length, Some(22));
    assert_eq!(limits.max_span_attribute_length, Some(33));
}

// ported from test_trace.py::TestSpanLimits::test_limits_values_code
#[test]
fn test_limits_values_code() {
    let r = || {
        Limit::Value(i64::from(
            RandomIdGenerator.generate_span_id() as u32 % 10_001,
        ))
    };
    let vals: Vec<Limit> = (0..8).map(|_| r()).collect();
    let n = |l: Limit| match l {
        Limit::Value(v) => Some(v as usize),
        Limit::Unset => None,
    };
    let limits = SpanLimits::resolve(
        LimitArgs {
            max_attributes: Some(vals[0]),
            max_events: Some(vals[1]),
            max_links: Some(vals[2]),
            max_span_attributes: Some(vals[3]),
            max_event_attributes: Some(vals[4]),
            max_link_attributes: Some(vals[5]),
            max_attribute_length: Some(vals[6]),
            max_span_attribute_length: Some(vals[7]),
        },
        &|_| None,
    )
    .unwrap();
    assert_eq!(limits.max_attributes, n(vals[0]));
    assert_eq!(limits.max_events, n(vals[1]));
    assert_eq!(limits.max_links, n(vals[2]));
    assert_eq!(limits.max_span_attributes, n(vals[3]));
    assert_eq!(limits.max_event_attributes, n(vals[4]));
    assert_eq!(limits.max_link_attributes, n(vals[5]));
    assert_eq!(limits.max_attribute_length, n(vals[6]));
    assert_eq!(limits.max_span_attribute_length, n(vals[7]));
}

// ported from test_trace.py::TestSpanLimits::test_limits_values_env
#[test]
fn test_limits_values_env() {
    let limits = limits_from_env(&[
        ("OTEL_ATTRIBUTE_COUNT_LIMIT", "11"),
        ("OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT", "12"),
        ("OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT", "13"),
        ("OTEL_LINK_ATTRIBUTE_COUNT_LIMIT", "14"),
        ("OTEL_SPAN_EVENT_COUNT_LIMIT", "15"),
        ("OTEL_SPAN_LINK_COUNT_LIMIT", "16"),
        ("OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT", "17"),
        ("OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT", "18"),
    ]);
    assert_eq!(limits.max_events, Some(15));
    assert_eq!(limits.max_links, Some(16));
    assert_eq!(limits.max_attributes, Some(11));
    assert_eq!(limits.max_span_attributes, Some(12));
    assert_eq!(limits.max_event_attributes, Some(13));
    assert_eq!(limits.max_link_attributes, Some(14));
    assert_eq!(limits.max_attribute_length, Some(17));
    assert_eq!(limits.max_span_attribute_length, Some(18));
}

// ported from test_trace.py::TestSpanLimits::test_span_limits_env
#[test]
fn test_span_limits_env() {
    let limits = limits_from_env(&[
        ("OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT", "13"),
        ("OTEL_SPAN_EVENT_COUNT_LIMIT", "7"),
        ("OTEL_SPAN_LINK_COUNT_LIMIT", "4"),
        ("OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT", "11"),
        ("OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT", "15"),
    ]);
    check_span_limits(&tracer_with(limits), 13, 7, 4, Some(11), Some(15));
}

// ported from test_trace.py::TestSpanLimits::test_span_limits_global_env
#[test]
fn test_span_limits_global_env() {
    let limits = limits_from_env(&[
        ("OTEL_ATTRIBUTE_COUNT_LIMIT", "13"),
        ("OTEL_SPAN_EVENT_COUNT_LIMIT", "7"),
        ("OTEL_SPAN_LINK_COUNT_LIMIT", "4"),
        ("OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT", "11"),
    ]);
    check_span_limits(&tracer_with(limits), 13, 7, 4, Some(11), Some(11));
}

// ported from test_trace.py::TestSpanLimits::test_span_limits_default_to_env
#[test]
fn test_span_limits_default_to_env() {
    let limits = limits_from_env(&[
        ("OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT", "10"),
        ("OTEL_SPAN_EVENT_COUNT_LIMIT", "20"),
        ("OTEL_SPAN_LINK_COUNT_LIMIT", "30"),
        ("OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT", "40"),
        ("OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT", "50"),
    ]);
    check_span_limits(&tracer_with(limits), 10, 20, 30, Some(40), Some(50));
}

// ported from test_trace.py::TestSpanLimits::test_span_limits_code
#[test]
fn test_span_limits_code() {
    let l = |n| Some(Limit::Value(n));
    let limits = SpanLimits::resolve(
        LimitArgs {
            max_attributes: l(11),
            max_events: l(15),
            max_links: l(13),
            max_attribute_length: l(9),
            max_span_attribute_length: l(25),
            ..LimitArgs::default()
        },
        &|_| None,
    )
    .unwrap();
    check_span_limits(&tracer_with(limits), 11, 15, 13, Some(9), Some(25));
}

// ported from test_trace.py::TestSpanLimits::test_span_no_limits_env
#[test]
fn test_span_no_limits_env() {
    let limits = limits_from_env(&[
        ("OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT", ""),
        ("OTEL_SPAN_EVENT_COUNT_LIMIT", ""),
        ("OTEL_SPAN_LINK_COUNT_LIMIT", ""),
        ("OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT", ""),
    ]);
    check_span_no_limits(&tracer_with(limits));
}

// ported from test_trace.py::TestSpanLimits::test_span_no_limits_code
#[test]
fn test_span_no_limits_code() {
    let u = Some(Limit::Unset);
    let limits = SpanLimits::resolve(
        LimitArgs {
            max_events: u,
            max_links: u,
            max_span_attributes: u,
            max_attribute_length: u,
            ..LimitArgs::default()
        },
        &|_| None,
    )
    .unwrap();
    check_span_no_limits(&tracer_with(limits));
}

// ported from test_trace.py::TestSpanLimits::test_span_zero_global_limit
#[test]
fn test_span_zero_global_limit() {
    let z = Some(Limit::Value(0));
    let limits = SpanLimits::resolve(
        LimitArgs {
            max_attributes: z,
            max_events: z,
            max_links: z,
            ..LimitArgs::default()
        },
        &|_| None,
    )
    .unwrap();
    check_span_limits(&tracer_with(limits), 0, 0, 0, None, None);
}

// ported from test_trace.py::TestSpanLimits::test_span_zero_global_nonzero_model
#[test]
fn test_span_zero_global_nonzero_model() {
    let z = Some(Limit::Value(0));
    let limits = SpanLimits::resolve(
        LimitArgs {
            max_attributes: z,
            max_events: z,
            max_links: z,
            max_span_attributes: Some(Limit::Value(15)),
            max_span_attribute_length: Some(Limit::Value(25)),
            ..LimitArgs::default()
        },
        &|_| None,
    )
    .unwrap();
    check_span_limits(&tracer_with(limits), 15, 0, 0, None, Some(25));
}

// ported from test_trace.py::TestSpanLimits::test_span_zero_global_unset_model
#[test]
fn test_span_zero_global_unset_model() {
    let u = Some(Limit::Unset);
    let limits = SpanLimits::resolve(
        LimitArgs {
            max_attributes: Some(Limit::Value(0)),
            max_events: u,
            max_links: u,
            max_span_attributes: u,
            max_attribute_length: u,
            ..LimitArgs::default()
        },
        &|_| None,
    )
    .unwrap();
    check_span_no_limits(&tracer_with(limits));
}

// ported from test_trace.py::TestSpanLimits::test_dropped_attributes
#[test]
fn test_dropped_attributes() {
    let span = span_with_dropped_attributes_events_links();
    assert_eq!(1, span.dropped_links());
    assert_eq!(2, span.dropped_attributes());
    assert_eq!(3, span.dropped_events());
    assert_eq!(2, span.events.get(0).unwrap().attributes.dropped());
    assert_eq!(2, span.links.get(0).unwrap().attributes.dropped());
}

// ported from test_trace.py::TestSpanLimits::test_invalid_env_vars_raise
#[test]
fn test_invalid_env_vars_raise() {
    let env_vars = [
        "OTEL_SPAN_EVENT_COUNT_LIMIT",
        "OTEL_SPAN_LINK_COUNT_LIMIT",
        "OTEL_ATTRIBUTE_COUNT_LIMIT",
        "OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT",
        "OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT",
        "OTEL_LINK_ATTRIBUTE_COUNT_LIMIT",
        "OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT",
    ];
    for env_var in env_vars {
        for bad_value in ["bad", "-1"] {
            let err = SpanLimits::resolve(LimitArgs::default(), &|k| {
                (k == env_var).then(|| bad_value.to_owned())
            })
            .unwrap_err();
            assert_eq!(
                err.0,
                format!("{env_var} must be a non-negative integer but got {bad_value}")
            );
        }
    }
}

// ported from test_trace.py::TestTraceFlags::test_constant_default
#[test]
fn test_constant_default() {
    assert_eq!(TraceFlags::DEFAULT.0, 0);
}
// ported from test_trace.py::TestTraceFlags::test_constant_sampled
#[test]
fn test_constant_sampled() {
    assert_eq!(TraceFlags::SAMPLED.0, 1);
}
// ported from test_trace.py::TestTraceFlags::test_constant_random_trace_id
#[test]
fn test_constant_random_trace_id() {
    assert_eq!(TraceFlags::RANDOM_TRACE_ID.0, 2);
}
// ported from test_trace.py::TestTraceFlags::test_get_default
#[test]
fn test_get_default() {
    let default = TraceFlags::default();
    assert_eq!(default, TraceFlags::DEFAULT);
    assert_eq!(default.0, 0);
    assert!(!default.sampled() && !default.random_trace_id());
}
// ported from test_trace.py::TestTraceFlags::test_sampled_true
#[test]
fn test_sampled_true() {
    assert!(TraceFlags(0xF1).sampled());
}
// ported from test_trace.py::TestTraceFlags::test_sampled_false
#[test]
fn test_sampled_false() {
    assert!(!TraceFlags(0xF0).sampled());
}
// ported from test_trace.py::TestTraceFlags::test_random_trace_id_true
#[test]
fn test_random_trace_id_true() {
    assert!(TraceFlags(0xF2).random_trace_id());
    assert!(TraceFlags(0xF3).random_trace_id());
}
// ported from test_trace.py::TestTraceFlags::test_random_trace_id_false
#[test]
fn test_random_trace_id_false() {
    assert!(!TraceFlags(0xF0).random_trace_id());
    assert!(!TraceFlags(0xF1).random_trace_id());
}
// ported from test_trace.py::TestTraceFlags::test_constant_default_trace_options
#[test]
fn test_constant_default_trace_options() {
    // `DEFAULT_TRACE_OPTIONS` is `TraceFlags.get_default()` and the flags of the invalid context
    // (`test_get_default` covers `get_default()` itself)
    assert_eq!(SpanContext::invalid().trace_flags, TraceFlags::DEFAULT);
}

// ported from test_trace.py::TestParentChildSpanException::test_parent_child_span_exception
#[test]
fn test_parent_child_span_exception() {
    let tracer = new_tracer();
    let exception = builtin_error("Exception", "exception");
    let mut parent = start(&tracer, "parent");
    let parent_ctx = parent.span_context().clone();
    let mut b = SpanBuilder::new("child");
    b.parent = Some(&parent_ctx);
    b.record_exception = false;
    b.set_status_on_exception = false;
    let mut child = recording(tracer.start_span(b));
    // the exception propagates through both context managers
    child.exit(Some(&exception));
    parent.exit(Some(&exception));

    assert_eq!(child.data().status.code, StatusCode::Unset);
    assert_eq!(child.data().status.description, None);
    assert_eq!(child.data().events.len(), 0);
    assert_eq!(parent.data().status.code, StatusCode::Error);
    assert_eq!(
        parent.data().status.description.as_deref(),
        Some("Exception: exception")
    );
    assert_eq!(event_attr(&parent, 0, "exception.type"), &s("Exception"));
    assert_eq!(event_attr(&parent, 0, "exception.message"), &s("exception"));
}

// ported from test_trace.py::TestParentChildSpanException::test_child_parent_span_exception
#[test]
fn test_child_parent_span_exception() {
    let tracer = new_tracer();
    let mut b = SpanBuilder::new("parent");
    b.record_exception = false;
    b.set_status_on_exception = false;
    let mut parent = recording(tracer.start_span(b));
    let parent_ctx = parent.span_context().clone();
    let mut child = start_child(&tracer, "child", &parent_ctx);
    child.exit(None);
    parent.exit(Some(&builtin_error("Exception", "exception")));
    assert_eq!(child.data().status.code, StatusCode::Unset);
    assert_eq!(child.data().status.description, None);
    assert_eq!(child.data().events.len(), 0);
    assert_eq!(parent.data().status.code, StatusCode::Unset);
    assert_eq!(parent.data().status.description, None);
    assert_eq!(parent.data().events.len(), 0);
}

// `__exit__` on an already ended span only warns about the second end()
#[test]
fn exit_on_ended_span_does_not_record() {
    let mut span = start(&new_tracer(), "s");
    span.end(None);
    let ((), logs) = diag::capture(|| span.exit(Some(&builtin_error("E", "m"))));
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].message, "Calling end() on an ended span.");
    assert_eq!(span.data().events.len(), 0);
    assert_eq!(span.data().status.code, StatusCode::Unset);
}

// ported from test_trace.py::TestTracerConfig::test_default
#[test]
fn test_tracer_config_default() {
    assert_eq!(TracerConfig::default(), TracerConfig { is_enabled: true });
}

// ported from test_trace.py::TestTracerConfig::test_equality
#[test]
fn test_tracer_config_equality() {
    let config = TracerConfig { is_enabled: true };
    assert_eq!(config, TracerConfig { is_enabled: true });
    assert_ne!(config, TracerConfig { is_enabled: false });
}

// ported from test_trace.py::TestTracerProvider::test_default_tracer_configurator
#[test]
fn test_default_tracer_configurator() {
    let provider = provider_with(None, None);
    let mk = |name: &str| {
        provider.tracer(InstrumentationScope::with_attributes(
            name,
            Some("library_version"),
            Some("schema_url"),
            vec![],
        ))
    };
    let tracer = mk("module_name");
    let other_tracer = mk("other_module_name");
    assert_eq!(tracer.scope().name, "module_name");
    assert_eq!(other_tracer.scope().name, "other_module_name");
    assert!(tracer.is_enabled());
    assert!(other_tracer.is_enabled());
    provider.set_tracer_configurator(default_tracer_configurator());
    assert!(tracer.is_enabled());
}

// ported from test_trace.py::TestTracerProvider::test_set_tracer_configurator_sets_default_tracer_config_if_configurator_raises
#[test]
fn test_set_tracer_configurator_sets_default_tracer_config_if_configurator_raises() {
    let provider = provider_with(None, None);
    let tracer = provider.tracer(InstrumentationScope::new(
        "module_name",
        Some("library_version"),
        None,
    ));
    provider.set_tracer_configurator(disable_tracer_configurator());
    assert!(!tracer.is_enabled());
    let ((), logs) = diag::capture(|| {
        provider.set_tracer_configurator(Box::new(|_| Err("ValueError()".into())))
    });
    assert!(
        tracer.is_enabled(),
        "a raising configurator falls back to the default config"
    );
    assert_eq!(logs.len(), 1);
}

fn rule_tracers(
    rules_for_module_name: bool,
) -> (TracerProvider, rustotel_core::Tracer, rustotel_core::Tracer) {
    let provider = provider_with(None, None);
    let mk = |name: &str| {
        provider.tracer(InstrumentationScope::with_attributes(
            name,
            Some("library_version"),
            Some("schema_url"),
            vec![],
        ))
    };
    let tracer = mk("module_name");
    let other = mk("other_module_name");
    assert!(tracer.is_enabled() && other.is_enabled());
    let rules: Vec<(rustotel_core::configurator::ScopePredicate, TracerConfig)> =
        if rules_for_module_name {
            vec![
                (
                    scope_name_matches_glob("module_name"),
                    TracerConfig { is_enabled: true },
                ),
                (
                    scope_name_matches_glob("other_module_name"),
                    TracerConfig { is_enabled: false },
                ),
            ]
        } else {
            vec![(
                scope_name_matches_glob("module_name"),
                TracerConfig { is_enabled: false },
            )]
        };
    provider.set_tracer_configurator(rule_based_tracer_configurator(RuleBasedConfigurator::new(
        rules,
        TracerConfig { is_enabled: true },
    )));
    (provider, tracer, other)
}

// ported from test_trace.py::TestTracerProvider::test_rule_based_tracer_configurator
#[test]
fn test_rule_based_tracer_configurator() {
    let (_p, tracer, other_tracer) = rule_tracers(true);
    assert!(tracer.is_enabled());
    assert!(!other_tracer.is_enabled());
}

// ported from test_trace.py::TestTracerProvider::test_rule_based_tracer_configurator_default_when_rules_dont_match
#[test]
fn test_rule_based_tracer_configurator_default_when_rules_dont_match() {
    let (_p, tracer, other_tracer) = rule_tracers(false);
    assert!(!tracer.is_enabled());
    assert!(other_tracer.is_enabled());
}
