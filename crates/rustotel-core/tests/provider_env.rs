// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `TracerProvider` behaviour that is resolved from the process environment.
//!
//! The environment is written once, before any test of this binary reads it; keep every variable
//! in [`set_environment`] and never set one from a test body (`set_var` races with concurrent
//! `getenv`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "test code"
)]

use rustotel_core::{
    InstrumentationScope, Resource, SpanBuilder, StartedSpan, TracerProvider, Value,
};
use std::sync::{Arc, Once};

fn set_environment() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        for (name, value) in [
            ("OTEL_TRACES_SAMPLER", "parentbased_traceidratio"),
            ("OTEL_TRACES_SAMPLER_ARG", "0.25"),
            ("OTEL_SPAN_EVENT_COUNT_LIMIT", "5"),
            ("OTEL_SPAN_LINK_COUNT_LIMIT", "6"),
            ("OTEL_SERVICE_NAME", "init-default-service"),
            ("OTEL_RESOURCE_ATTRIBUTES", "deployment.environment=test"),
            ("OTEL_EXPERIMENTAL_RESOURCE_DETECTORS", "process"),
        ] {
            std::env::set_var(name, value);
        }
    });
}

fn string(value: &str) -> Value {
    Value::String(value.to_owned())
}

fn this_pid() -> Value {
    Value::Int(i64::from(std::process::id()))
}

// ported from test_trace.py::TestTracerProvider::test_tracer_provider_init_default
//
// Upstream patches `Resource.create` and the sampler lookup and asserts each was consulted; here
// the real lookups run and their results are checked.
#[test]
fn test_tracer_provider_init_default() {
    set_environment();
    let provider = TracerProvider::builder().build().unwrap();

    assert!(provider.id_generator().is_trace_id_random());
    assert!(
        provider
            .sampler()
            .description()
            .starts_with("ParentBased{root:TraceIdRatioBased{0.25},"),
        "sampler from OTEL_TRACES_SAMPLER: {}",
        provider.sampler().description()
    );
    let limits = provider.span_limits();
    assert_eq!(limits.max_events, Some(5));
    assert_eq!(limits.max_links, Some(6));
    assert_eq!(
        limits.max_attributes,
        Some(128),
        "unset limits keep the default"
    );
    let resource = provider.resource();
    assert_eq!(
        resource.get("service.name"),
        Some(&string("init-default-service"))
    );
    assert_eq!(
        resource.get("deployment.environment"),
        Some(&string("test"))
    );
    assert_eq!(
        resource.get("telemetry.sdk.language"),
        Some(&string("python"))
    );
    assert_eq!(resource.get("process.pid"), Some(&this_pid()));
    assert!(!provider.is_disabled());
}

// `_update_resource` / `_handle_fork`: the process-dependent attributes (here the `process`
// detector, enabled by the environment) are merged over the current resource
// (ported in spirit from test_trace.py::TestTracer::test_tracer_provider_updates_process_dependent_resource_after_fork,
// whose real `os.fork` flow is exercised by the Python bindings' conformance suite)
#[test]
fn after_fork_child_merges_the_process_dependent_resource() {
    set_environment();
    let stale = Resource::new(
        vec![
            ("process.pid".to_owned(), Value::Int(-1)),
            ("keep".to_owned(), string("me")),
        ],
        None,
    );
    let provider = TracerProvider::builder()
        .sampler(rustotel_core::sampling::default_on())
        .resource(stale)
        .build()
        .unwrap();
    let tracer = provider.tracer(InstrumentationScope::new("x", None, None));
    let StartedSpan::Recording(before) = tracer.start_span(SpanBuilder::new("before")) else {
        panic!("default_on records");
    };
    assert_eq!(tracer.resource().get("process.pid"), Some(&Value::Int(-1)));

    provider.after_fork_child();

    let resource = provider.resource();
    assert_eq!(resource.get("process.pid"), Some(&this_pid()));
    assert_eq!(resource.get("keep"), Some(&string("me")));
    assert!(Arc::ptr_eq(&tracer.resource(), &resource));
    assert_eq!(
        before.data().resource.get("process.pid"),
        Some(&Value::Int(-1)),
        "spans started before the fork keep the resource they started with"
    );
}
