// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Ports `SpanProcessor` (`sdk/trace/__init__.py:80-135`) and `SimpleSpanProcessor`
//! (`sdk/trace/export/__init__.py:88-140`) of opentelemetry-python 1.45.3.
//!
//! Deviation from Python: the processors do not attach `_SUPPRESS_INSTRUMENTATION_KEY` to the
//! ambient context around `exporter.export`. Core has no ambient context; the Python bindings
//! do it in the wrapper they put around Python-level exporters, and the Rust OTLP exporter never
//! creates spans.

use crate::diag;
use crate::export::SpanExporter;
use crate::guard::{catch, lock};
use crate::span::{Span, SpanData};
use crate::types::SpanContext;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) const EXPORT_LOGGER: &str = "opentelemetry.sdk.trace.export";

/// Hooks called by the tracer at the lifecycle points of a span.
///
/// Processors are shared between threads and called synchronously on the thread that starts or
/// ends the span, so every method must be cheap and must not block on I/O unless that is the
/// processor's purpose (`SimpleSpanProcessor`).
pub trait SpanProcessor: Send + Sync {
    /// Called when a recording span starts, with the explicit parent context if there is one.
    /// May mutate the span (Python processors may).
    fn on_start(&self, _span: &mut Span, _parent: Option<&SpanContext>) {}

    /// `_on_ending`: called synchronously on the ending thread after the end time is set and
    /// the attributes are frozen, before `on_end` of ANY processor.
    fn on_ending(&self, _span: &Span) {}

    /// `false` when [`on_start`](Self::on_start) and [`on_ending`](Self::on_ending) are the
    /// default no-ops, so the tracer can skip them without taking the processor list. Must stay
    /// `true` for a processor that overrides either hook.
    #[must_use]
    fn has_lifecycle_hooks(&self) -> bool {
        true
    }

    /// Called with the frozen span data after the span ended. Called for unsampled recording
    /// spans too: processors that export must check the sampled flag themselves.
    fn on_end(&self, span: Arc<SpanData>);

    /// Flushes and releases the processor. May be called more than once; later calls must be
    /// harmless.
    fn shutdown(&self) {}

    /// `true` when everything queued was processed within `timeout`.
    fn force_flush(&self, _timeout: Duration) -> bool {
        true
    }
}

/// `SimpleSpanProcessor`: exports each sampled span synchronously in `on_end`, on the thread
/// that ended it. Exports from concurrent threads are serialised. A span that ends after
/// [`shutdown`](SpanProcessor::shutdown) is dropped with a warning.
pub struct SimpleSpanProcessor {
    exporter: Mutex<Box<dyn SpanExporter>>,
    shut_down: AtomicBool,
}

impl SimpleSpanProcessor {
    /// Wraps `exporter`; it is shut down with the processor.
    pub fn new(exporter: Box<dyn SpanExporter>) -> Self {
        SimpleSpanProcessor {
            exporter: Mutex::new(exporter),
            shut_down: AtomicBool::new(false),
        }
    }
}

impl SpanProcessor for SimpleSpanProcessor {
    fn has_lifecycle_hooks(&self) -> bool {
        false
    }

    /// Unsampled spans are ignored (`span.context.trace_flags.sampled`), spans after `shutdown`
    /// are dropped with a warning. A panic of the exporter is caught and logged ("Exception
    /// while exporting Span.").
    fn on_end(&self, span: Arc<SpanData>) {
        if !span.context.trace_flags.sampled() {
            return;
        }
        if self.shut_down.load(Ordering::Acquire) {
            diag::warn(
                EXPORT_LOGGER,
                "Processor is already shutdown, ignoring call",
            );
            return;
        }
        let mut exporter = lock(&self.exporter);
        if let Err(message) = catch(|| exporter.export(std::slice::from_ref(&span))) {
            diag::error(
                EXPORT_LOGGER,
                &format!("Exception while exporting Span.\n{message}"),
            );
        }
    }

    fn shutdown(&self) {
        self.shut_down.store(true, Ordering::Release);
        lock(&self.exporter).shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::test_support::span;
    use crate::export::{ExportResult, InMemorySpanExporter};

    struct Recording(Arc<Mutex<Vec<String>>>, Arc<Mutex<bool>>);
    impl SpanExporter for Recording {
        fn export(&mut self, spans: &[Arc<SpanData>]) -> ExportResult {
            self.0
                .lock()
                .unwrap()
                .extend(spans.iter().map(|s| s.name.clone()));
            ExportResult::Success
        }
        fn shutdown(&mut self) {
            *self.1.lock().unwrap() = true;
        }
    }

    // ported from tests/trace/export/test_export.py::TestSimpleSpanProcessor::test_simple_span_processor
    // (hand-built spans in end order; the tracer-driven version is in tests/test_export.rs)
    #[test]
    fn test_simple_span_processor() {
        let names = Arc::new(Mutex::new(Vec::new()));
        let shut = Arc::new(Mutex::new(false));
        let sp = SimpleSpanProcessor::new(Box::new(Recording(names.clone(), shut.clone())));
        for n in ["xxx", "bar", "foo"] {
            sp.on_end(span(n, true));
        }
        assert_eq!(*names.lock().unwrap(), ["xxx", "bar", "foo"]);
        sp.shutdown();
        assert!(*shut.lock().unwrap());
    }

    // ported from ...::test_simple_span_processor_not_sampled
    #[test]
    fn test_simple_span_processor_not_sampled() {
        let names = Arc::new(Mutex::new(Vec::new()));
        let sp = SimpleSpanProcessor::new(Box::new(Recording(names.clone(), Arc::default())));
        for n in ["foo", "bar", "xxx"] {
            sp.on_end(span(n, false));
        }
        assert!(names.lock().unwrap().is_empty());
    }

    struct Panicking;
    impl SpanExporter for Panicking {
        fn export(&mut self, _spans: &[Arc<SpanData>]) -> ExportResult {
            panic!("exporter blew up")
        }
    }

    // ported from ...::TestSimpleSpanProcessor::test_metrics (the error half: an exception of
    // the exporter does not propagate out of `on_end`; the metrics half is not-applicable)
    #[test]
    fn test_simple_span_processor_exporter_error_is_contained() {
        let sp = SimpleSpanProcessor::new(Box::new(Panicking));
        sp.on_end(span("a", true));
        // the processor still works afterwards (the mutex is not left poisoned)
        sp.on_end(span("b", true));
        sp.shutdown();
    }

    // ported from ...::TestSimpleSpanProcessor::test_metrics_already_shutdown (the export half:
    // the exporter is not called after `shutdown`; the metrics half is not-applicable)
    #[test]
    fn test_simple_span_processor_metrics_already_shutdown() {
        let names = Arc::new(Mutex::new(Vec::new()));
        let sp = SimpleSpanProcessor::new(Box::new(Recording(names.clone(), Arc::default())));
        sp.on_end(span("foo", true));
        sp.shutdown();
        let ((), logs) = diag::capture(|| sp.on_end(span("bar", true)));
        assert_eq!(*names.lock().unwrap(), ["foo"]);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].logger, "opentelemetry.sdk.trace.export");
        assert_eq!(
            logs[0].message,
            "Processor is already shutdown, ignoring call"
        );
    }

    #[test]
    fn simple_span_processor_force_flush_is_true() {
        let sp = SimpleSpanProcessor::new(Box::new(InMemorySpanExporter::new()));
        assert!(sp.force_flush(Duration::from_millis(1)));
    }
}
