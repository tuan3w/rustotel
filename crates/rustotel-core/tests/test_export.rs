// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Tracer-driven ports of `opentelemetry-sdk/tests/trace/export/test_export.py`,
//! `test_in_memory_span_exporter.py` and `tests/trace/test_span_processor.py` (the processor
//! callbacks that `tests/test_trace.rs` does not already cover). The exporter/processor level
//! ports are inline `#[cfg(test)]` modules of `src/{export,processor}.rs` and
//! `src/batch/tests.rs`; see `porting/core-b.md`.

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

use harness::*;
use rustotel_core::batch::{BatchConfig, BatchSpanProcessor};
use rustotel_core::export::{ExportResult, InMemorySpanExporter, SpanExporter};
use rustotel_core::processor::SimpleSpanProcessor;
use rustotel_core::types::TraceFlags;
use rustotel_core::{
    sampling, InstrumentationScope, Span, SpanContext, SpanData, SpanProcessor, Tracer,
    TracerProvider,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// `MySpanExporter`: appends the span names to a shared list.
struct NameExporter {
    destination: Arc<Mutex<Vec<String>>>,
    is_shutdown: Arc<Mutex<bool>>,
}

impl SpanExporter for NameExporter {
    fn export(&mut self, spans: &[Arc<SpanData>]) -> ExportResult {
        self.destination
            .lock()
            .unwrap()
            .extend(spans.iter().map(|s| s.name.clone()));
        ExportResult::Success
    }
    fn shutdown(&mut self) {
        *self.is_shutdown.lock().unwrap() = true;
    }
}

type NameExporterParts = (NameExporter, Arc<Mutex<Vec<String>>>, Arc<Mutex<bool>>);

fn name_exporter() -> NameExporterParts {
    let destination = Arc::new(Mutex::new(Vec::new()));
    let is_shutdown = Arc::new(Mutex::new(false));
    (
        NameExporter {
            destination: destination.clone(),
            is_shutdown: is_shutdown.clone(),
        },
        destination,
        is_shutdown,
    )
}

fn tracer_of(provider: &TracerProvider) -> Tracer {
    provider.tracer(InstrumentationScope::new("test_export", None, None))
}

/// `with tracer.start_as_current_span("foo"): with ...("bar"): with ...("xxx"): pass`.
fn nested(tracer: &Tracer) {
    let mut outer = start(tracer, "foo");
    let outer_ctx = outer.span_context().clone();
    let mut bar = start_child(tracer, "bar", &outer_ctx);
    let bar_ctx = bar.span_context().clone();
    let mut xxx = start_child(tracer, "xxx", &bar_ctx);
    xxx.exit(None);
    bar.exit(None);
    outer.exit(None);
}

// ported from tests/trace/export/test_export.py::TestSimpleSpanProcessor::test_simple_span_processor
#[test]
fn test_simple_span_processor() {
    let provider = provider_with(None, None);
    let tracer = tracer_of(&provider);
    let (exporter, names, is_shutdown) = name_exporter();
    let span_processor = Arc::new(SimpleSpanProcessor::new(Box::new(exporter)));
    provider.add_span_processor(span_processor.clone());

    nested(&tracer);
    assert_eq!(*names.lock().unwrap(), ["xxx", "bar", "foo"]);

    span_processor.shutdown();
    assert!(*is_shutdown.lock().unwrap());
}

// ported from ...::TestSimpleSpanProcessor::test_simple_span_processor_no_context (spans that are
// never made active: the Rust API has no ambient context, every span here is such a span)
#[test]
fn test_simple_span_processor_no_context() {
    let provider = provider_with(None, None);
    let tracer = tracer_of(&provider);
    let (exporter, names, _) = name_exporter();
    provider.add_span_processor(Arc::new(SimpleSpanProcessor::new(Box::new(exporter))));
    let mut outer = start(&tracer, "foo");
    let mut bar = start(&tracer, "bar");
    let mut xxx = start(&tracer, "xxx");
    xxx.exit(None);
    bar.exit(None);
    outer.exit(None);
    assert_eq!(*names.lock().unwrap(), ["xxx", "bar", "foo"]);
}

/// `mock.Mock(wraps=processor)`: remembers the parent context `on_start` received.
struct ParentSpy {
    inner: Arc<dyn SpanProcessor>,
    started: Mutex<Vec<(String, Option<SpanContext>)>>,
}

impl SpanProcessor for ParentSpy {
    fn on_start(&self, span: &mut Span, parent: Option<&SpanContext>) {
        self.started
            .lock()
            .unwrap()
            .push((span.data().name.clone(), parent.cloned()));
        self.inner.on_start(span, parent);
    }
    fn on_end(&self, span: Arc<SpanData>) {
        self.inner.on_end(span)
    }
    fn shutdown(&self) {
        self.inner.shutdown()
    }
}

// ported from ...::TestSimpleSpanProcessor::test_on_start_accepts_context
#[test]
fn test_on_start_accepts_context() {
    let provider = provider_with(None, None);
    let tracer = tracer_of(&provider);
    let (exporter, _, _) = name_exporter();
    let spy = Arc::new(ParentSpy {
        inner: Arc::new(SimpleSpanProcessor::new(Box::new(exporter))),
        started: Mutex::new(Vec::new()),
    });
    provider.add_span_processor(spy.clone());

    // `context = Context()`: no parent
    let span = start(&tracer, "foo");
    assert_eq!(
        *spy.started.lock().unwrap(),
        vec![("foo".to_string(), None)]
    );
    // an explicit parent context is passed through unchanged
    let parent = SpanContext::new(
        0x1234,
        0x5678,
        false,
        TraceFlags::SAMPLED,
        Arc::new(rustotel_core::TraceState::new()),
    );
    let child = start_child(&tracer, "bar", &parent);
    assert_eq!(
        spy.started.lock().unwrap()[1],
        ("bar".to_string(), Some(parent))
    );
    drop((span, child));
}

// ported from ...::TestSimpleSpanProcessor::test_simple_span_processor_not_sampled
#[test]
fn test_simple_span_processor_not_sampled() {
    let provider = TracerProvider::builder()
        .sampler(sampling::always_off())
        .span_limits(limits_no_env())
        .resource(rustotel_core::Resource::empty())
        .build()
        .unwrap();
    let tracer = tracer_of(&provider);
    let (exporter, names, _) = name_exporter();
    provider.add_span_processor(Arc::new(SimpleSpanProcessor::new(Box::new(exporter))));
    // ALWAYS_OFF: the tracer returns non-recording spans, nothing reaches the processor
    let _ctx = non_recording(tracer.start_span(rustotel_core::SpanBuilder::new("foo")));
    assert!(names.lock().unwrap().is_empty());
}

// ported from ...::TestBatchSpanProcessor::test_on_start_accepts_parent_context
#[test]
fn test_on_start_accepts_parent_context() {
    let (exporter, _, _) = name_exporter();
    let bsp = BatchSpanProcessor::new(Box::new(exporter), BatchConfig::default()).unwrap();
    let spy = Arc::new(ParentSpy {
        inner: bsp.clone(),
        started: Mutex::new(Vec::new()),
    });
    let provider = provider_with(None, None);
    provider.add_span_processor(spy.clone());
    let tracer = tracer_of(&provider);
    let span = start(&tracer, "foo");
    assert_eq!(
        *spy.started.lock().unwrap(),
        vec![("foo".to_string(), None)]
    );
    drop(span);
    bsp.shutdown();
}

// ported from ...::TestBatchSpanProcessor::test_batch_span_processor_not_sampled
#[test]
fn test_batch_span_processor_not_sampled() {
    let provider = TracerProvider::builder()
        .sampler(sampling::always_off())
        .span_limits(limits_no_env())
        .resource(rustotel_core::Resource::empty())
        .build()
        .unwrap();
    let tracer = tracer_of(&provider);
    let (exporter, names, _) = name_exporter();
    let config = BatchConfig {
        max_queue_size: 256,
        max_export_batch_size: 64,
        schedule_delay: Duration::from_millis(100),
        export_timeout: Duration::from_millis(30000),
    };
    let bsp = BatchSpanProcessor::new(Box::new(exporter), config).unwrap();
    provider.add_span_processor(bsp.clone());
    let mut span = start_unsampled_or_skip(&tracer);
    if let Some(span) = span.as_mut() {
        span.end(None);
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(bsp.force_flush(Duration::from_secs(30)));
    assert_eq!(names.lock().unwrap().len(), 0);
    bsp.shutdown();
}

/// With ALWAYS_OFF the tracer yields `NonRecording`: there is no span to end.
fn start_unsampled_or_skip(tracer: &Tracer) -> Option<Span> {
    match tracer.start_span(rustotel_core::SpanBuilder::new("foo")) {
        rustotel_core::StartedSpan::Recording(span) => Some(span),
        rustotel_core::StartedSpan::NonRecording(_) => None,
    }
}

// ported from ...::TestBatchSpanProcessor::test_metrics (provider-driven part: a stuck export,
// a full queue and `provider.force_flush`; the metric instruments are not-applicable)
#[test]
fn test_metrics() {
    use std::sync::Condvar;
    struct Gated {
        started: Arc<(Mutex<usize>, Condvar)>,
        run: Arc<(Mutex<bool>, Condvar)>,
        exported: Arc<Mutex<Vec<String>>>,
    }
    impl SpanExporter for Gated {
        fn export(&mut self, spans: &[Arc<SpanData>]) -> ExportResult {
            *self.started.0.lock().unwrap() += 1;
            self.started.1.notify_all();
            let (m, cv) = &*self.run;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            self.exported
                .lock()
                .unwrap()
                .extend(spans.iter().map(|s| s.name.clone()));
            ExportResult::Success
        }
    }
    let started = Arc::new((Mutex::new(0usize), Condvar::new()));
    let run = Arc::new((Mutex::new(false), Condvar::new()));
    let exported = Arc::new(Mutex::new(Vec::new()));
    let config = BatchConfig {
        max_queue_size: 1,
        max_export_batch_size: 1,
        schedule_delay: Duration::from_millis(1_000_000_000),
        export_timeout: Duration::from_millis(30000),
    };
    let bsp = BatchSpanProcessor::new(
        Box::new(Gated {
            started: started.clone(),
            run: run.clone(),
            exported: exported.clone(),
        }),
        config,
    )
    .unwrap();
    let provider = provider_with(None, None);
    provider.add_span_processor(bsp.clone());
    let tracer = tracer_of(&provider);

    let mut outer = start(&tracer, "foo");
    outer.end(None);
    // wait for the span to be sent to the exporter
    {
        let (m, cv) = &*started;
        let mut n = m.lock().unwrap();
        while *n == 0 {
            n = cv.wait(n).unwrap();
        }
    }
    // queue empty, export in progress: this span is queued
    start(&tracer, "bar").end(None);
    // queue full: this span replaces bar
    start(&tracer, "baz").end(None);
    let stats = bsp.stats();
    assert_eq!(
        (stats.dropped, stats.queue_len, stats.queue_high_water),
        (1, 1, 1)
    );

    *run.0.lock().unwrap() = true;
    run.1.notify_all();
    assert!(provider.force_flush(Duration::from_secs(30)));
    start(&tracer, "failed").end(None);
    assert!(provider.force_flush(Duration::from_secs(30)));
    assert_eq!(*exported.lock().unwrap(), ["foo", "baz", "failed"]);
    let stats = bsp.stats();
    assert_eq!((stats.exported, stats.dropped, stats.queue_len), (3, 1, 0));
    provider.shutdown();
}

// ---- test_in_memory_span_exporter.py -------------------------------------------------------

fn in_memory_setup() -> (Tracer, InMemorySpanExporter) {
    let provider = provider_with(None, None);
    let tracer = tracer_of(&provider);
    let memory_exporter = InMemorySpanExporter::new();
    provider.add_span_processor(Arc::new(SimpleSpanProcessor::new(Box::new(
        memory_exporter.clone(),
    ))));
    nested(&tracer);
    (tracer, memory_exporter)
}

// ported from tests/trace/export/test_in_memory_span_exporter.py::TestInMemorySpanExporter::test_get_finished_spans
#[test]
fn test_get_finished_spans() {
    let (_tracer, memory_exporter) = in_memory_setup();
    let names: Vec<String> = memory_exporter
        .get_finished_spans()
        .iter()
        .map(|s| s.name.clone())
        .collect();
    assert_eq!(names, ["xxx", "bar", "foo"]);
}

// ported from ...::test_clear
#[test]
fn test_clear() {
    let (_tracer, memory_exporter) = in_memory_setup();
    memory_exporter.clear();
    assert_eq!(memory_exporter.get_finished_spans().len(), 0);
}

// ported from ...::test_shutdown
#[test]
fn test_shutdown() {
    let (tracer, mut memory_exporter) = in_memory_setup();
    assert_eq!(memory_exporter.get_finished_spans().len(), 3);
    memory_exporter.shutdown();
    // after shutdown no new spans are accepted
    nested(&tracer);
    assert_eq!(memory_exporter.get_finished_spans().len(), 3);
}

// ---- test_span_processor.py ----------------------------------------------------------------

/// `MySpanProcessor` (does NOT implement `_on_ending`): start/end events in a shared list.
struct MySpanProcessor {
    name: &'static str,
    list: Arc<Mutex<Vec<String>>>,
}

impl SpanProcessor for MySpanProcessor {
    fn on_start(&self, span: &mut Span, _parent: Option<&SpanContext>) {
        self.list
            .lock()
            .unwrap()
            .push(format!("{}:{}:start", self.name, span.data().name));
    }
    fn on_end(&self, span: Arc<SpanData>) {
        self.list
            .lock()
            .unwrap()
            .push(format!("{}:{}:end", self.name, span.name));
    }
}

/// `MyExtendedSpanProcessor`: also implements `_on_ending`.
struct MyExtendedSpanProcessor(MySpanProcessor);

impl SpanProcessor for MyExtendedSpanProcessor {
    fn on_start(&self, span: &mut Span, parent: Option<&SpanContext>) {
        self.0.on_start(span, parent)
    }
    fn on_ending(&self, span: &Span) {
        self.0
            .list
            .lock()
            .unwrap()
            .push(format!("{}:{}:ending", self.0.name, span.data().name));
    }
    fn on_end(&self, span: Arc<SpanData>) {
        self.0.on_end(span)
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

// ported from tests/trace/test_span_processor.py::TestSpanProcessor::test_span_processor_with_on_ending
#[test]
fn test_span_processor_with_on_ending() {
    let provider = provider_with(None, None);
    let tracer = tracer_of(&provider);
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let sp1 = Arc::new(MyExtendedSpanProcessor(MySpanProcessor {
        name: "SP1",
        list: calls.clone(),
    }));
    let sp2 = Arc::new(MyExtendedSpanProcessor(MySpanProcessor {
        name: "SP2",
        list: calls.clone(),
    }));

    // span processors are created but not added to the provider yet
    nested(&tracer);
    assert_eq!(calls.lock().unwrap().len(), 0);

    provider.add_span_processor(sp1);
    nested(&tracer);
    assert_eq!(
        *calls.lock().unwrap(),
        strings(&[
            "SP1:foo:start",
            "SP1:bar:start",
            "SP1:xxx:start",
            "SP1:xxx:ending",
            "SP1:xxx:end",
            "SP1:bar:ending",
            "SP1:bar:end",
            "SP1:foo:ending",
            "SP1:foo:end",
        ])
    );

    calls.lock().unwrap().clear();
    provider.add_span_processor(sp2);
    nested(&tracer);
    assert_eq!(
        *calls.lock().unwrap(),
        strings(&[
            "SP1:foo:start",
            "SP2:foo:start",
            "SP1:bar:start",
            "SP2:bar:start",
            "SP1:xxx:start",
            "SP2:xxx:start",
            "SP1:xxx:ending",
            "SP2:xxx:ending",
            "SP1:xxx:end",
            "SP2:xxx:end",
            "SP1:bar:ending",
            "SP2:bar:ending",
            "SP1:bar:end",
            "SP2:bar:end",
            "SP1:foo:ending",
            "SP2:foo:ending",
            "SP1:foo:end",
            "SP2:foo:end",
        ])
    );
}

// ported from ...::TestSpanProcessor::test_on_ending_not_implemented_does_not_raise
#[test]
fn test_on_ending_not_implemented_does_not_raise() {
    let provider = provider_with(None, None);
    let tracer = tracer_of(&provider);
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    // does not implement on_ending
    provider.add_span_processor(Arc::new(MySpanProcessor {
        name: "SP1",
        list: calls.clone(),
    }));
    nested(&tracer);
    assert_eq!(
        *calls.lock().unwrap(),
        strings(&[
            "SP1:foo:start",
            "SP1:bar:start",
            "SP1:xxx:start",
            "SP1:xxx:end",
            "SP1:bar:end",
            "SP1:foo:end",
        ])
    );
}

// ported from tests/trace/test_span_processor.py::TestConcurrentMultiSpanProcessor::test_batch_span_processor_fork
// (real fork: pytest conformance `tests/conformance`; here the provider-level contract that the
// fork hook relies on: a BSP behind a provider keeps exporting after `reinit` of the registry)
#[test]
fn provider_with_batch_processor_flushes_and_shuts_down() {
    let provider = provider_with(None, None);
    let tracer = tracer_of(&provider);
    let (exporter, names, is_shutdown) = name_exporter();
    let bsp = BatchSpanProcessor::new(
        Box::new(exporter),
        BatchConfig {
            schedule_delay: Duration::from_secs(30),
            ..BatchConfig::default()
        },
    )
    .unwrap();
    provider.add_span_processor(bsp);
    nested(&tracer);
    let before = Instant::now();
    assert!(provider.force_flush(Duration::from_secs(5)));
    assert_eq!(*names.lock().unwrap(), ["xxx", "bar", "foo"]);
    provider.shutdown();
    assert!(*is_shutdown.lock().unwrap());
    assert!(before.elapsed() < Duration::from_secs(5));
}
