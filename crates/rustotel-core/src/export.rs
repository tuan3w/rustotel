// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Ports `SpanExporter` and `SpanExportResult` (`sdk/trace/export/__init__.py:50-82`) and
//! `InMemorySpanExporter` (`sdk/trace/export/in_memory_span_exporter.py`).
//!
//! Deviations from Python: `SpanExporter::export` takes `&mut self` (one driver thread at a
//! time, so exporters need no internal locking); `shutdown` cannot interrupt an export that is
//! in flight, which is what [`SpanExporter::cancel_handle`] is for; `force_flush` and the
//! `timeout_millis` argument of `shutdown` are absent because no processor ever uses them.

use crate::guard::lock;
use crate::span::SpanData;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// `SpanExportResult`: the outcome of one [`SpanExporter::export`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExportResult {
    /// Every span of the batch was delivered.
    Success,
    /// The batch was not delivered (it is not retried by the processors).
    Failure,
}

/// Destination of finished spans.
///
/// A processor drives an exporter from one thread at a time (hence `&mut self`), but may move it
/// between threads (hence `Send`). A panic in any method is caught and logged by the
/// processors; the exporter is then used again.
pub trait SpanExporter: Send {
    /// Delivers `spans` (never empty).
    fn export(&mut self, spans: &[Arc<SpanData>]) -> ExportResult;

    /// Releases the resources of the exporter when the owning processor shuts down; `export`
    /// is not called afterwards.
    fn shutdown(&mut self) {}

    /// Returns a function that cuts an in-flight [`export`](Self::export) short (aborts a retry
    /// backoff, ...), or `None` when exports cannot be interrupted.
    ///
    /// It is taken once, before the exporter moves to the worker thread, and may be called from
    /// any thread at any time. `BatchSpanProcessor::shutdown` calls it when its timeout expires
    /// while an export is running: the counterpart of the Python `exporter.shutdown()` that
    /// interrupts a running `export`.
    fn cancel_handle(&self) -> Option<CancelHandle> {
        None
    }

    /// Called in a forked child on the exporter that survived the fork, before it is used
    /// again: drop connections and other state that belong to the parent process.
    fn after_fork_child(&mut self) {}

    /// Returns a function that builds a fresh exporter equivalent to this one, or `None` when
    /// it cannot be rebuilt.
    ///
    /// It is taken once, before the exporter moves to the worker thread. A processor calls it in
    /// a forked child whose exporter was checked out by a thread that does not exist there (an
    /// export was in flight at the fork), so that the child does not lose its exporter for good.
    fn factory(&self) -> Option<ExporterFactory> {
        None
    }
}

/// See [`SpanExporter::factory`]: `None` when the exporter cannot be built (again).
pub type ExporterFactory = Arc<dyn Fn() -> Option<Box<dyn SpanExporter>> + Send + Sync>;

/// See [`SpanExporter::cancel_handle`].
pub type CancelHandle = Arc<dyn Fn() + Send + Sync>;

/// `InMemorySpanExporter`: keeps the exported spans in memory. Clones share the same storage
/// and the same shutdown flag.
#[derive(Clone, Default)]
pub struct InMemorySpanExporter {
    spans: Arc<Mutex<VecDeque<Arc<SpanData>>>>,
    stopped: Arc<AtomicBool>,
    max_spans: Option<usize>,
}

impl InMemorySpanExporter {
    /// An unbounded exporter.
    pub fn new() -> Self {
        Self::default()
    }

    /// `InMemorySpanExporter(max_spans=...)`: with `Some(n)` the oldest spans are dropped
    /// beyond `n` (`Some(0)` stores nothing); `None` is unbounded.
    pub fn with_max_spans(max_spans: Option<usize>) -> Self {
        InMemorySpanExporter {
            max_spans,
            ..Self::default()
        }
    }

    /// Forgets every stored span.
    pub fn clear(&self) {
        lock(&self.spans).clear();
    }

    /// The stored spans, oldest first.
    pub fn get_finished_spans(&self) -> Vec<Arc<SpanData>> {
        lock(&self.spans).iter().cloned().collect()
    }
}

impl SpanExporter for InMemorySpanExporter {
    /// Fails (and stores nothing) after [`shutdown`](Self::shutdown).
    fn export(&mut self, spans: &[Arc<SpanData>]) -> ExportResult {
        if self.stopped.load(Ordering::Acquire) {
            return ExportResult::Failure;
        }
        let mut stored = lock(&self.spans);
        for span in spans {
            if let Some(max) = self.max_spans {
                if stored.len() >= max {
                    stored.pop_front();
                }
                if max == 0 {
                    continue;
                }
            }
            stored.push_back(span.clone());
        }
        ExportResult::Success
    }

    fn shutdown(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::attributes::{BoundedAttributes, BoundedVec};
    use crate::resource::Resource;
    use crate::scope::InstrumentationScope;
    use crate::span::SpanData;
    use crate::tracestate::TraceState;
    use crate::types::{SpanContext, SpanKind, Status, TraceFlags};
    use std::sync::Arc;

    /// A finished span built by hand (the tracer is exercised by its own tests).
    pub fn span(name: &str, sampled: bool) -> Arc<SpanData> {
        Arc::new(SpanData {
            name: name.to_owned(),
            context: SpanContext::new(
                1,
                2,
                false,
                if sampled {
                    TraceFlags::SAMPLED
                } else {
                    TraceFlags::DEFAULT
                },
                Arc::new(TraceState::new()),
            ),
            parent: None,
            kind: SpanKind::Internal,
            start_time: 1,
            end_time: Some(2),
            attributes: BoundedAttributes::new(None, None),
            events: BoundedVec::new(None),
            links: BoundedVec::new(None),
            status: Status::unset(),
            resource: Arc::new(Resource::empty()),
            scope: Arc::new(InstrumentationScope::new("test", None, None)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::span;
    use super::*;

    fn names(e: &InMemorySpanExporter) -> Vec<String> {
        e.get_finished_spans()
            .iter()
            .map(|s| s.name.clone())
            .collect()
    }

    // ported from tests/trace/export/test_in_memory_span_exporter.py::TestInMemorySpanExporter::test_get_finished_spans
    // (the tracer-driven scenario is `tests/test_export.rs`; here the export order)
    #[test]
    fn test_get_finished_spans() {
        let mut e = InMemorySpanExporter::new();
        for n in ["xxx", "bar", "foo"] {
            e.export(&[span(n, true)]);
        }
        assert_eq!(names(&e), ["xxx", "bar", "foo"]);
    }

    // ported from ...::test_clear
    #[test]
    fn test_clear() {
        let mut e = InMemorySpanExporter::new();
        e.export(&[span("a", true)]);
        e.clear();
        assert_eq!(e.get_finished_spans().len(), 0);
    }

    // ported from ...::test_shutdown
    #[test]
    fn test_shutdown() {
        let mut e = InMemorySpanExporter::new();
        e.export(&[span("a", true), span("b", true), span("c", true)]);
        assert_eq!(e.get_finished_spans().len(), 3);
        e.shutdown();
        e.export(&[span("d", true)]);
        assert_eq!(
            e.get_finished_spans().len(),
            3,
            "after shutdown no new spans are accepted"
        );
    }

    // ported from ...::test_return_code
    #[test]
    fn test_return_code() {
        let mut e = InMemorySpanExporter::new();
        let spans = [span("name", true)];
        assert_eq!(e.export(&spans), ExportResult::Success);
        e.shutdown();
        assert_eq!(e.export(&spans), ExportResult::Failure);
    }

    // ported from ...::test_max_spans_limit
    #[test]
    fn test_max_spans_limit() {
        let mut e = InMemorySpanExporter::with_max_spans(Some(2));
        e.export(&[
            span("span1", true),
            span("span2", true),
            span("span3", true),
        ]);
        assert_eq!(names(&e), ["span2", "span3"]);
    }

    // ported from ...::test_max_spans_none_is_unlimited
    #[test]
    fn test_max_spans_none_is_unlimited() {
        let mut e = InMemorySpanExporter::with_max_spans(None);
        let s = span("name", true);
        e.export(&vec![s; 100]);
        assert_eq!(e.get_finished_spans().len(), 100);
    }

    #[test]
    fn clones_share_storage_and_max_zero_stores_nothing() {
        let e = InMemorySpanExporter::new();
        let mut writer = e.clone();
        writer.export(&[span("a", true)]);
        assert_eq!(names(&e), ["a"]);
        writer.shutdown();
        assert_eq!(
            e.clone().export(&[span("b", true)]),
            ExportResult::Failure,
            "the stop flag is shared"
        );
        let mut z = InMemorySpanExporter::with_max_spans(Some(0));
        z.export(&[span("a", true)]);
        assert!(z.get_finished_spans().is_empty());
    }
}
