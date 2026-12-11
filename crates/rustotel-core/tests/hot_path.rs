// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Hot-path sanity check (`cargo test --release -p rustotel-core --test hot_path -- --ignored --nocapture`):
//! start + end of an attribute-less span through the tracer, with and without a processor.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "test code"
)]

use rustotel_core::{
    sampling, InstrumentationScope, Resource, SpanBuilder, SpanData, SpanKind, SpanProcessor,
    StartedSpan, Tracer, TracerProvider,
};
use std::sync::Arc;
use std::time::Instant;

struct Noop;
impl SpanProcessor for Noop {
    fn on_end(&self, _span: Arc<SpanData>) {}
}

fn provider() -> TracerProvider {
    TracerProvider::builder()
        .sampler(sampling::default_on())
        .resource(Resource::empty())
        .build()
        .unwrap()
}

fn start_and_end(tracer: &Tracer) {
    let mut builder = SpanBuilder::new("GET /");
    builder.kind = SpanKind::Server;
    let StartedSpan::Recording(mut span) = tracer.start_span(builder) else {
        panic!("the default sampler records every span");
    };
    span.end(None);
}

fn run(label: &str, provider: TracerProvider) {
    let tracer = provider.tracer(InstrumentationScope::new("bench", None, None));
    for _ in 0..10_000 {
        start_and_end(&tracer);
    }
    let n = 200_000u32;
    let t = Instant::now();
    for _ in 0..n {
        start_and_end(&tracer);
    }
    println!(
        "{label}: {:.0} ns per start+end",
        t.elapsed().as_nanos() as f64 / f64::from(n)
    );
}

#[test]
#[ignore]
fn start_end_span_cost() {
    run("no processor", provider());
    let p = provider();
    p.add_span_processor(Arc::new(Noop));
    run("noop processor", p);
}
