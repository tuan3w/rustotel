// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Ports of `tests/trace/export/test_export.py::TestBatchSpanProcessor` and
//! `tests/shared_internal/test_batch_processor.py`, plus Rust-only checks of the queue, the
//! shutdown protocol and the fork hook.

use super::*;
use crate::env::py_int;
use crate::export::test_support::span;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;

/// Tests that touch `OTEL_BSP_*` run one at a time.
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    _serialise: MutexGuard<'static, ()>,
}
impl EnvGuard {
    fn set(vars: &[(&str, &str)]) -> EnvGuard {
        let g = lock(&ENV_LOCK);
        for n in [
            OTEL_BSP_MAX_QUEUE_SIZE,
            OTEL_BSP_SCHEDULE_DELAY,
            OTEL_BSP_MAX_EXPORT_BATCH_SIZE,
            OTEL_BSP_EXPORT_TIMEOUT,
        ] {
            std::env::remove_var(n);
        }
        for (k, v) in vars {
            std::env::set_var(k, v);
        }
        EnvGuard { _serialise: g }
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        for n in [
            OTEL_BSP_MAX_QUEUE_SIZE,
            OTEL_BSP_SCHEDULE_DELAY,
            OTEL_BSP_MAX_EXPORT_BATCH_SIZE,
            OTEL_BSP_EXPORT_TIMEOUT,
        ] {
            std::env::remove_var(n);
        }
    }
}

/// `MySpanExporter` / `Mock()` of the upstream tests: records the batches it receives.
#[derive(Clone, Default)]
struct Recorder {
    batches: Arc<Mutex<Vec<Vec<String>>>>,
    shut_down: Arc<AtomicBool>,
    export_sleep: Duration,
    /// when set, `export` blocks until the flag is true (from call `ungated_calls + 1` on)
    gate: Option<Arc<(Mutex<bool>, Condvar)>>,
    ungated_calls: u64,
    fail: Arc<AtomicBool>,
    panic: Arc<AtomicBool>,
    calls: Arc<AtomicU64>,
}

impl SpanExporter for Recorder {
    fn export(&mut self, spans: &[Arc<SpanData>]) -> ExportResult {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.panic.load(Ordering::SeqCst) {
            panic!("export panicked");
        }
        if let Some(gate) = self.gate.as_ref().filter(|_| call > self.ungated_calls) {
            let (m, cv) = &**gate;
            let mut open = lock(m);
            while !*open {
                open = cv.wait(open).unwrap();
            }
        }
        std::thread::sleep(self.export_sleep);
        lock(&self.batches).push(spans.iter().map(|s| s.name.clone()).collect());
        if self.fail.load(Ordering::SeqCst) {
            ExportResult::Failure
        } else {
            ExportResult::Success
        }
    }
    fn shutdown(&mut self) {
        self.shut_down.store(true, Ordering::SeqCst);
    }
}

impl Recorder {
    fn names(&self) -> Vec<String> {
        lock(&self.batches).iter().flatten().cloned().collect()
    }
    fn batch_count(&self) -> usize {
        lock(&self.batches).len()
    }
}

fn cfg(queue: usize, batch: usize, delay_ms: u64) -> BatchConfig {
    BatchConfig {
        max_queue_size: queue,
        max_export_batch_size: batch,
        schedule_delay: Duration::from_millis(delay_ms),
        export_timeout: Duration::from_millis(500),
    }
}

/// Polls until `cond` holds. The limit only turns a hang into a failure; no assertion depends
/// on how long it took.
fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Far above what any of the bounded operations needs, and below the 30 s the code under
/// test would take if it waited for what it must not wait for.
const HANG: Duration = Duration::from_secs(10);

/// Runs `f` on its own thread and fails instead of hanging when it does not return.
fn run_bounded<R: Send + 'static>(
    what: &str,
    limit: Duration,
    f: impl FnOnce() -> R + Send + 'static,
) -> R {
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(f());
    });
    result
        .recv_timeout(limit)
        .unwrap_or_else(|_| panic!("{what} did not return"))
}

fn open(gate: &Arc<(Mutex<bool>, Condvar)>) {
    *lock(&gate.0) = true;
    gate.1.notify_all();
}

fn worker_finished(inner: &Inner) -> bool {
    lock(&inner.state).worker_finished
}

/// Every accepted span is in exactly one place (see [`BatchStats`]).
fn assert_balanced(stats: BatchStats, accepted: u64) {
    let accounted = stats.exported
        + stats.dropped
        + stats.failed
        + stats.discarded_at_fork
        + stats.in_flight
        + stats.queue_len;
    assert_eq!(accounted, accepted, "{stats:?}");
}

/// A [`Recorder`] that can be rebuilt after a fork: `replacement` shares its storage and is
/// never gated; `None` models an exporter that cannot be rebuilt.
struct Rebuildable {
    live: Recorder,
    replacement: Option<Recorder>,
}

impl SpanExporter for Rebuildable {
    fn export(&mut self, spans: &[Arc<SpanData>]) -> ExportResult {
        self.live.export(spans)
    }
    fn shutdown(&mut self) {
        self.live.shutdown();
    }
    fn factory(&self) -> Option<ExporterFactory> {
        let replacement = self.replacement.clone();
        Some(Arc::new(move || {
            replacement
                .clone()
                .map(|exporter| Box::new(exporter) as Box<dyn SpanExporter>)
        }))
    }
}

// ported from tests/trace/export/test_export.py::TestBatchSpanProcessor::test_args_env_var
#[test]
fn test_args_env_var() {
    let _g = EnvGuard::set(&[
        (OTEL_BSP_MAX_QUEUE_SIZE, "10"),
        (OTEL_BSP_SCHEDULE_DELAY, "2"),
        (OTEL_BSP_MAX_EXPORT_BATCH_SIZE, "3"),
        (OTEL_BSP_EXPORT_TIMEOUT, "4"),
    ]);
    let c = BatchConfig::from_env().unwrap();
    assert_eq!(c.max_queue_size, 10);
    assert_eq!(c.schedule_delay, Duration::from_millis(2));
    assert_eq!(c.max_export_batch_size, 3);
    assert_eq!(c.export_timeout, Duration::from_millis(4));
    let p = BatchSpanProcessor::from_env(Box::new(Recorder::default())).unwrap();
    assert_eq!(p.config(), &c);
    p.shutdown();
}

// ported from ...::test_args_env_var_defaults
#[test]
fn test_args_env_var_defaults() {
    let _g = EnvGuard::set(&[]);
    let c = BatchConfig::from_env().unwrap();
    assert_eq!(c, BatchConfig::default());
    assert_eq!(c.max_queue_size, 2048);
    assert_eq!(c.schedule_delay, Duration::from_millis(5000));
    assert_eq!(c.max_export_batch_size, 512);
    assert_eq!(c.export_timeout, Duration::from_millis(30000));
}

// ported from ...::test_args_env_var_value_error
#[test]
fn test_args_env_var_value_error() {
    let _g = EnvGuard::set(&[
        (OTEL_BSP_MAX_QUEUE_SIZE, "a"),
        (OTEL_BSP_SCHEDULE_DELAY, " "),
        (OTEL_BSP_MAX_EXPORT_BATCH_SIZE, "One"),
        (OTEL_BSP_EXPORT_TIMEOUT, "@"),
    ]);
    assert_eq!(BatchConfig::from_env().unwrap(), BatchConfig::default());
}

// ported from ...::test_batch_span_processor_parameters
#[test]
fn test_batch_span_processor_parameters() {
    let new = |q: i64, d: i64, b: i64| BatchConfig::from_millis(q, d, b, 30000);
    // zero / negative max_queue_size
    assert_eq!(
        new(0, 5000, 512).unwrap_err().to_string(),
        "max_queue_size must be a positive integer."
    );
    assert!(new(-500, 5000, 512).is_err());
    // zero / negative schedule_delay_millis
    assert_eq!(
        new(2048, 0, 512).unwrap_err().to_string(),
        "schedule_delay_millis must be positive."
    );
    assert!(new(2048, -500, 512).is_err());
    // zero / negative max_export_batch_size
    assert_eq!(
        new(2048, 5000, 0).unwrap_err().to_string(),
        "max_export_batch_size must be a positive integer."
    );
    assert!(new(2048, 5000, -500).is_err());
    // max_export_batch_size > max_queue_size
    assert_eq!(
        new(256, 5000, 512).unwrap_err().to_string(),
        "max_export_batch_size must be less than or equal to max_queue_size."
    );
    // the processor constructor validates field-built configs too
    let bad = BatchConfig {
        max_queue_size: 0,
        ..BatchConfig::default()
    };
    assert!(BatchSpanProcessor::new(Box::new(Recorder::default()), bad).is_err());
    let bad = BatchConfig {
        schedule_delay: Duration::ZERO,
        ..BatchConfig::default()
    };
    assert!(BatchSpanProcessor::new(Box::new(Recorder::default()), bad).is_err());
    let bad = BatchConfig {
        max_queue_size: 4,
        max_export_batch_size: 5,
        ..BatchConfig::default()
    };
    assert!(BatchSpanProcessor::new(Box::new(Recorder::default()), bad).is_err());
}

#[test]
fn env_values_follow_python_int_parsing() {
    assert_eq!(py_int(" 12 "), Some(12));
    assert_eq!(py_int("+7"), Some(7));
    assert_eq!(py_int("-3"), Some(-3));
    assert_eq!(py_int("1_000"), Some(1000));
    for bad in [
        "", " ", "_1", "1_", "1__0", "1.5", "0x10", "a", "--1", "1e3",
    ] {
        assert_eq!(py_int(bad), None, "{bad:?}");
    }
    let _g = EnvGuard::set(&[(OTEL_BSP_MAX_QUEUE_SIZE, "-5")]);
    assert_eq!(
        BatchConfig::from_env().unwrap_err().to_string(),
        "max_queue_size must be a positive integer."
    );
    drop(_g);
    let _g = EnvGuard::set(&[
        (OTEL_BSP_MAX_QUEUE_SIZE, "10"),
        (OTEL_BSP_MAX_EXPORT_BATCH_SIZE, "11"),
    ]);
    assert!(BatchConfig::from_env().is_err());
}

// ported from ...::test_batch_span_processor_not_sampled
#[test]
fn test_batch_span_processor_not_sampled() {
    let rec = Recorder::default();
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(256, 64, 100)).unwrap();
    p.on_end(span("foo", false));
    assert!(p.force_flush(Duration::from_secs(5)));
    assert_eq!(rec.names().len(), 0);
    assert_eq!(p.stats(), BatchStats::default());
    p.shutdown();
}

// ported from tests/shared_internal/test_batch_processor.py::TestBatchProcessor::test_telemetry_exported_once_batch_size_reached
#[test]
fn test_telemetry_exported_once_batch_size_reached() {
    let rec = Recorder::default();
    // the 30 s schedule delay must be interrupted when the batch size is reached
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(15, 15, 30000)).unwrap();
    for _ in 0..15 {
        p.on_end(span("s", true));
    }
    wait_until("the batch export", || rec.batch_count() == 1);
    // the final flush finds nothing left: the batch was exported exactly once
    p.shutdown();
    assert_eq!(rec.batch_count(), 1, "exported exactly once");
    assert_eq!(rec.batches.lock().unwrap()[0].len(), 15);
}

// ported from ...::test_telemetry_exported_once_schedule_delay_reached
#[test]
fn test_telemetry_exported_once_schedule_delay_reached() {
    let rec = Recorder::default();
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(15, 15, 100)).unwrap();
    p.on_end(span("only", true));
    wait_until("the scheduled export", || rec.batch_count() == 1);
    p.shutdown();
    assert_eq!(*rec.batches.lock().unwrap(), vec![vec!["only".to_string()]]);
}

// ported from ...::test_telemetry_flushed_before_shutdown_and_dropped_after_shutdown
#[test]
fn test_telemetry_flushed_before_shutdown_and_dropped_after_shutdown() {
    let rec = Recorder::default();
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(15, 15, 30000)).unwrap();
    p.on_end(span("before", true));
    p.shutdown();
    assert_eq!(
        *rec.batches.lock().unwrap(),
        vec![vec!["before".to_string()]]
    );
    assert!(
        rec.shut_down.load(Ordering::SeqCst),
        "exporter.shutdown() was called"
    );
    // this one is ignored
    p.on_end(span("after", true));
    assert_eq!(rec.batch_count(), 1);
    assert_eq!(p.stats().queue_len, 0);
}

// ported from ...::test_force_flush_flushes_telemetry
#[test]
fn test_force_flush_flushes_telemetry() {
    let rec = Recorder::default();
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(15, 15, 30000)).unwrap();
    for _ in 0..10 {
        p.on_end(span("s", true));
    }
    assert!(p.force_flush(Duration::from_secs(5)));
    assert_eq!(
        *rec.batches.lock().unwrap(),
        vec![vec!["s".to_string(); 10]]
    );
    p.shutdown();
    assert!(
        !p.force_flush(Duration::from_secs(1)),
        "force_flush after shutdown is False"
    );
}

// ported from ...::test_batch_telemetry_record_processor_fork (a real fork is exercised by
// tests/conformance; here `reinit_after_fork` runs in-process after the old worker is stopped)
#[test]
fn test_batch_telemetry_record_processor_fork() {
    let rec = Recorder::default();
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(200, 10, 30000)).unwrap();
    for _ in 0..9 {
        p.on_end(span("parent", true));
    }
    // simulate the child: the old worker thread does not exist there
    let old = p.inner();
    {
        let mut st = lock(&old.state);
        st.shutdown = true;
        st.shutdown_timeout_exceeded = true;
        st.wake = true;
    }
    old.worker_cv.notify_all();
    wait_until("the old worker", || lock(&old.state).worker_finished);
    {
        let mut st = lock(&old.state);
        st.shutdown = false;
        st.shutdown_timeout_exceeded = false;
        st.worker_finished = false;
    }
    rec.shut_down.store(false, Ordering::SeqCst);
    p.reinit_after_fork();
    assert_eq!(
        p.stats().queue_len,
        0,
        "the child starts with an empty queue"
    );
    for _ in 0..100 {
        p.on_end(span("child", true));
    }
    assert!(p.force_flush(Duration::from_secs(5)));
    // 100 spans with a batch size of 10: exactly 10 batches of 10
    wait_until("child batches", || rec.batch_count() == 10);
    assert!(rec
        .batches
        .lock()
        .unwrap()
        .iter()
        .all(|b| b.len() == 10 && b.iter().all(|n| n == "child")));
    p.shutdown();
    assert!(rec.shut_down.load(Ordering::SeqCst));
}

#[test]
fn registry_tracks_live_processors() {
    let p = BatchSpanProcessor::new(Box::new(Recorder::default()), cfg(10, 5, 1000)).unwrap();
    let weak = Arc::downgrade(&p);
    let registered = || {
        lock(&REGISTRY)
            .iter()
            .filter(|entry| entry.ptr_eq(&weak))
            .map(Weak::strong_count)
            .collect::<Vec<_>>()
    };
    assert_eq!(registered(), [1], "registered once, alive");
    drop(p);
    assert!(
        registered().iter().all(|&alive| alive == 0),
        "a dropped processor is not revived by the fork hook"
    );
}

// ported from ...::test_record_processor_is_garbage_collected
#[test]
fn test_record_processor_is_garbage_collected() {
    let rec = Recorder::default();
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), BatchConfig::default()).unwrap();
    let weak = Arc::downgrade(&p);
    let inner = Arc::downgrade(&p.inner());
    p.shutdown();
    drop(p);
    assert!(weak.upgrade().is_none());
    wait_until("the worker to release the processor state", || {
        inner.upgrade().is_none()
    });
}

// ported from ...::test_shutdown_allows_1_export_to_finish. Deviation: the exporter's
// `shutdown` cannot interrupt an in-flight export (`&mut self`), so the second export runs to
// completion in the background; what is kept is "shutdown returns after its timeout, the
// thread is not killed, the third export is never made". The second export blocks on a gate
// instead of sleeping, so nothing depends on scheduling.
#[test]
fn test_shutdown_allows_1_export_to_finish() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let rec = Recorder {
        gate: Some(gate.clone()),
        ungated_calls: 1,
        ..Recorder::default()
    };
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(200, 1, 30000)).unwrap();
    let inner = p.inner();
    for _ in 0..3 {
        p.on_end(span("s", true));
    }
    wait_until("the second export to block", || {
        rec.calls.load(Ordering::SeqCst) == 2
    });
    let timeout = Duration::from_millis(300);
    let before = Instant::now();
    p.shutdown_with_timeout(timeout);
    assert!(
        before.elapsed() >= timeout,
        "shutdown waits for its timeout"
    );
    assert!(
        !rec.shut_down.load(Ordering::SeqCst),
        "the exporter is busy: its shutdown is deferred"
    );
    // second export in flight, third span written off at the deadline
    assert_balanced(p.stats(), 3);
    assert_eq!((p.stats().exported, p.stats().failed), (1, 1));
    open(&gate);
    wait_until("the worker to end", || worker_finished(&inner));
    assert!(rec.shut_down.load(Ordering::SeqCst));
    assert_eq!(
        rec.calls.load(Ordering::SeqCst),
        2,
        "the third export is never made"
    );
    assert_eq!(rec.batch_count(), 2);
    assert_balanced(p.stats(), 3);
}

/// `MockExporterForTesting` of the upstream test: `export` sleeps on an event that
/// `shutdown` (here: the cancel handle) sets, and fails when it was interrupted.
#[derive(Clone)]
struct Sleepy {
    event: Arc<(Mutex<bool>, Condvar)>,
    sleep: Duration,
    /// the first calls return at once
    quick_calls: u64,
    calls: Arc<AtomicU64>,
    interrupted: Arc<AtomicBool>,
    after_shutdown_calls: Arc<AtomicU64>,
    shut_down: Arc<AtomicBool>,
}

impl SpanExporter for Sleepy {
    fn export(&mut self, _spans: &[Arc<SpanData>]) -> ExportResult {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.shut_down.load(Ordering::SeqCst) {
            self.after_shutdown_calls.fetch_add(1, Ordering::SeqCst);
            return ExportResult::Failure;
        }
        if call <= self.quick_calls {
            return ExportResult::Success;
        }
        let (m, cv) = &*self.event;
        let (guard, _) = cv
            .wait_timeout_while(lock(m), self.sleep, |set| !*set)
            .unwrap();
        if *guard {
            self.interrupted.store(true, Ordering::SeqCst);
            return ExportResult::Failure;
        }
        ExportResult::Success
    }
    fn shutdown(&mut self) {
        self.shut_down.store(true, Ordering::SeqCst);
        *lock(&self.event.0) = true;
        self.event.1.notify_all();
    }
    fn cancel_handle(&self) -> Option<CancelHandle> {
        let event = self.event.clone();
        Some(Arc::new(move || {
            *lock(&event.0) = true;
            event.1.notify_all();
        }))
    }
}

// ported from tests/shared_internal/test_batch_processor.py::TestBatchProcessor::test_shutdown_allows_1_export_to_finish
// (the sleeps are replaced by an event only the cancel handle sets): with the exporter's
// cancel handle the export in flight IS interrupted by shutdown, like Python's
// `exporter.shutdown()` does.
#[test]
fn test_shutdown_allows_1_export_to_finish_cancel_interrupts() {
    let ex = Sleepy {
        event: Arc::new((Mutex::new(false), Condvar::new())),
        sleep: Duration::from_secs(60),
        quick_calls: 1,
        calls: Arc::default(),
        interrupted: Arc::default(),
        after_shutdown_calls: Arc::default(),
        shut_down: Arc::default(),
    };
    let p = BatchSpanProcessor::new(Box::new(ex.clone()), cfg(200, 1, 30000)).unwrap();
    let inner = p.inner();
    for _ in 0..3 {
        p.on_end(span("s", true));
    }
    wait_until("the second export to block", || {
        ex.calls.load(Ordering::SeqCst) == 2
    });
    p.shutdown_with_timeout(Duration::from_millis(300));
    wait_until("the worker to end", || worker_finished(&inner));
    // the second call was interrupted by shutdown, the third call was never made
    assert!(ex.interrupted.load(Ordering::SeqCst));
    assert!(ex.shut_down.load(Ordering::SeqCst));
    assert_eq!(ex.calls.load(Ordering::SeqCst), 2);
    assert_eq!(ex.after_shutdown_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn shutdown_is_idempotent_and_waits_for_the_final_flush() {
    let rec = Recorder {
        export_sleep: Duration::from_millis(20),
        ..Recorder::default()
    };
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(100, 10, 30000)).unwrap();
    for i in 0..25 {
        p.on_end(span(&format!("s{i}"), true));
    }
    p.shutdown();
    p.shutdown();
    assert_eq!(rec.names().len(), 25);
    assert_eq!(p.stats().exported, 25);
    assert_balanced(p.stats(), 25);
    assert!(rec.shut_down.load(Ordering::SeqCst));
}

// not in upstream: BatchProcessor.emit semantics (deque(maxlen) + appendleft)
#[test]
fn full_queue_drops_the_oldest_and_counts() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let rec = Recorder {
        gate: Some(gate.clone()),
        ..Recorder::default()
    };
    // batch size 1 and queue size 3: the worker takes the first span and blocks in export
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(3, 1, 30000)).unwrap();
    p.on_end(span("first", true));
    wait_until("the first export to start", || {
        rec.calls.load(Ordering::SeqCst) == 1
    });
    for n in ["a", "b", "c", "d", "e"] {
        p.on_end(span(n, true));
    }
    let stats = p.stats();
    assert_eq!(stats.dropped, 2, "a and b were evicted");
    assert_eq!(stats.queue_len, 3);
    assert_eq!(stats.queue_high_water, 3);
    assert_eq!(stats.in_flight, 1, "first is being exported");
    assert_balanced(stats, 6);
    open(&gate);
    assert!(p.force_flush(Duration::from_secs(5)));
    p.shutdown();
    assert_eq!(
        rec.names(),
        ["first", "c", "d", "e"],
        "oldest dropped, order preserved"
    );
    let stats = p.stats();
    assert_eq!(stats.exported, 4);
    assert_eq!(stats.export_errors, 0);
    assert_balanced(stats, 6);
}

// ported from ...::TestBatchSpanProcessor::test_metrics (the queue_full part of the
// scenario; the metric instruments are not-applicable)
#[test]
fn test_metrics_queue_full_scenario() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let rec = Recorder {
        gate: Some(gate.clone()),
        ..Recorder::default()
    };
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(1, 1, 1_000_000_000)).unwrap();
    p.on_end(span("foo", true));
    wait_until("foo to reach the exporter", || {
        rec.calls.load(Ordering::SeqCst) == 1
    });
    // queue empty, export in progress: this span is queued
    p.on_end(span("bar", true));
    // queue full: bar is dropped in favour of baz (Python: `appendleft` pushes the oldest out)
    p.on_end(span("baz", true));
    let s = p.stats();
    assert_eq!((s.dropped, s.queue_len), (1, 1));
    open(&gate);
    assert!(p.force_flush(Duration::from_secs(5)));
    assert_eq!(rec.names(), ["foo", "baz"]);
    // the exporter raises on the third call
    rec.panic.store(true, Ordering::SeqCst);
    p.on_end(span("failed", true));
    assert!(p.force_flush(Duration::from_secs(5)));
    let s = p.stats();
    assert_eq!((s.exported, s.export_errors, s.dropped), (2, 1, 1));
    assert_eq!(s.failed, 1, "the span of the panicked export");
    assert_balanced(s, 4);
    p.shutdown();
}

// ported from ...::TestBatchSpanProcessor::test_metrics_already_shutdown (the export half: a
// span that ends after `shutdown` is not exported; the `already_shutdown` metric is
// not-applicable)
#[test]
fn test_batch_span_processor_metrics_already_shutdown() {
    let rec = Recorder::default();
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(100, 50, 50)).unwrap();
    p.on_end(span("foo", true));
    p.shutdown();
    let ((), logs) = diag::capture(|| p.on_end(span("bar", true)));
    assert_eq!(rec.names(), ["foo"]);
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].level, Level::Info);
    assert_eq!(logs[0].message, "Shutdown called, ignoring Span.");
    assert_eq!(p.stats().exported, 1);
}

#[test]
fn exporter_failure_and_panic_do_not_kill_the_worker() {
    let rec = Recorder::default();
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(100, 2, 30000)).unwrap();
    rec.panic.store(true, Ordering::SeqCst);
    p.on_end(span("p1", true));
    p.on_end(span("p2", true));
    wait_until("the panicking export", || {
        rec.calls.load(Ordering::SeqCst) == 1 && p.stats().export_errors == 1
    });
    rec.panic.store(false, Ordering::SeqCst);
    rec.fail.store(true, Ordering::SeqCst);
    p.on_end(span("f1", true));
    p.on_end(span("f2", true));
    wait_until("the failing export", || p.stats().export_errors == 2);
    rec.fail.store(false, Ordering::SeqCst);
    p.on_end(span("ok1", true));
    p.on_end(span("ok2", true));
    wait_until("the good export", || p.stats().exported == 2);
    assert_eq!(rec.names(), ["f1", "f2", "ok1", "ok2"]);
    assert_eq!(p.stats().export_errors, 2);
    p.shutdown();
    let stats = p.stats();
    assert_eq!((stats.exported, stats.failed), (2, 4));
    assert_balanced(stats, 6);
}

#[test]
fn schedule_delay_exports_below_the_batch_size() {
    let rec = Recorder::default();
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(100, 50, 50)).unwrap();
    for i in 0..3 {
        p.on_end(span(&format!("s{i}"), true));
    }
    wait_until("the timed export", || rec.names().len() == 3);
    p.shutdown();
}

#[test]
fn force_flush_times_out_while_an_export_is_in_flight() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let rec = Recorder {
        gate: Some(gate.clone()),
        ..Recorder::default()
    };
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(100, 1, 30000)).unwrap();
    p.on_end(span("blocked", true));
    wait_until("the export to start", || {
        rec.calls.load(Ordering::SeqCst) == 1
    });
    p.on_end(span("queued", true));
    let timeout = Duration::from_millis(100);
    let before = Instant::now();
    assert!(!p.force_flush(timeout));
    assert!(
        before.elapsed() >= timeout,
        "force_flush waits for its timeout"
    );
    open(&gate);
    assert!(p.force_flush(Duration::from_secs(5)));
    assert_eq!(rec.names(), ["blocked", "queued"]);
    p.shutdown();
}

#[test]
fn shutdown_during_an_in_flight_export_defers_the_exporter_shutdown() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let rec = Recorder {
        gate: Some(gate.clone()),
        ..Recorder::default()
    };
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(100, 1, 30000)).unwrap();
    p.on_end(span("blocked", true));
    wait_until("the export to start", || {
        rec.calls.load(Ordering::SeqCst) == 1
    });
    p.shutdown_with_timeout(Duration::from_millis(100));
    assert!(
        !rec.shut_down.load(Ordering::SeqCst),
        "cannot shut down an exporter that is exporting"
    );
    open(&gate);
    wait_until("the deferred exporter shutdown", || {
        rec.shut_down.load(Ordering::SeqCst)
    });
}

#[test]
fn producer_path_does_not_wait_for_the_exporter() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let rec = Recorder {
        gate: Some(gate.clone()),
        ..Recorder::default()
    };
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(8, 4, 30000)).unwrap();
    for _ in 0..4 {
        p.on_end(span("x", true));
    }
    wait_until("the export to block", || {
        rec.calls.load(Ordering::SeqCst) == 1
    });
    // the gate stays closed until every producer call returned: a producer that waited for
    // the exporter would never finish
    let producer = p.clone();
    run_bounded("producers behind a stuck exporter", HANG, move || {
        for _ in 0..10_000 {
            producer.on_end(span("y", true));
        }
    });
    assert_eq!(p.stats().queue_len, 8);
    assert_eq!(p.stats().dropped, 10_000 - 8);
    open(&gate);
    p.shutdown();
    assert_balanced(p.stats(), 10_004);
}

// ported from tests/shared_internal/test_batch_processor.py::TestCommonFuncs::test_duplicate_logs_filter_works
#[test]
fn test_duplicate_logs_filter_works() {
    let config = cfg(10, 5, 1000);
    let inner = Inner::new(
        Arc::new(config.clone()),
        None,
        State::running(&config, ExporterSlot::Lost),
    );
    let ((), records) = diag::capture(|| {
        inner.log_in_window(Level::Info, "dedupe-test-message", 1);
        inner.log_in_window(Level::Info, "dedupe-test-message", 1);
        // a different message resets the filter
        inner.log_in_window(Level::Info, "other", 1);
        inner.log_in_window(Level::Info, "dedupe-test-message", 1);
        inner.log_in_window(Level::Info, "dedupe-test-message", 1);
        // a new window and a different level log again
        inner.log_in_window(Level::Info, "dedupe-test-message", 2);
        inner.log_in_window(Level::Warning, "dedupe-test-message", 2);
    });
    let seen: Vec<_> = records
        .iter()
        .map(|record| {
            (
                record.level,
                record.logger.as_str(),
                record.message.as_str(),
            )
        })
        .collect();
    let message = "dedupe-test-message";
    assert_eq!(
        seen,
        [
            (Level::Info, SHARED_LOGGER, message),
            (Level::Info, SHARED_LOGGER, "other"),
            (Level::Info, SHARED_LOGGER, message),
            (Level::Info, SHARED_LOGGER, message),
            (Level::Warning, SHARED_LOGGER, message),
        ]
    );
}

// not in upstream: two processors that alternate their messages must not defeat each other's
// filter (the filter state is per processor, not per process)
#[test]
fn duplicate_log_filters_are_per_processor() {
    let config = cfg(10, 5, 1000);
    let processor = || {
        Inner::new(
            Arc::new(config.clone()),
            None,
            State::running(&config, ExporterSlot::Lost),
        )
    };
    let (first, second) = (processor(), processor());
    let ((), records) = diag::capture(|| {
        first.log_in_window(Level::Warning, "A", 1);
        second.log_in_window(Level::Warning, "B", 1);
        first.log_in_window(Level::Warning, "A", 1);
        second.log_in_window(Level::Warning, "B", 1);
    });
    let seen: Vec<_> = records.iter().map(|r| r.message.as_str()).collect();
    assert_eq!(seen, ["A", "B"]);
}

// not in upstream: the worker flag is cleared by the drain itself, never by a later step that
// could overwrite a wakeup raised in between
#[test]
fn take_batch_clears_wake_only_when_less_than_a_batch_remains() {
    let config = cfg(100, 3, 30000);
    let mut state = State::running(&config, ExporterSlot::Lost);
    state.queue.extend((0..7).map(|_| span("s", true)));
    state.wake = true;
    let mut batch = Vec::new();
    state.take_batch(&config, &mut batch);
    assert_eq!((batch.len(), state.queue.len()), (3, 4));
    assert_eq!(state.in_flight, 3);
    assert!(state.wake, "a full batch is still queued");
    state.take_batch(&config, &mut batch);
    assert!(!state.wake, "one span left: nothing to wake the worker for");
}

// not in upstream: producers racing the worker never leave a full batch waiting for the 30 s
// schedule delay (a lost wakeup would make this time out)
#[test]
fn no_wakeup_is_lost_under_concurrent_producers() {
    const PRODUCERS: usize = 4;
    const PER_PRODUCER: usize = 2500;
    let rec = Recorder {
        export_sleep: Duration::from_micros(50),
        ..Recorder::default()
    };
    let p = BatchSpanProcessor::new(Box::new(rec), cfg(100_000, 10, 30000)).unwrap();
    let producers: Vec<_> = (0..PRODUCERS)
        .map(|_| {
            let p = p.clone();
            std::thread::spawn(move || {
                for _ in 0..PER_PRODUCER {
                    p.on_end(span("s", true));
                }
            })
        })
        .collect();
    for producer in producers {
        producer.join().unwrap();
    }
    wait_until("every full batch to be exported", || {
        p.stats().exported == (PRODUCERS * PER_PRODUCER) as u64
    });
    assert_eq!(p.stats().dropped, 0);
    p.shutdown();
    assert_balanced(p.stats(), (PRODUCERS * PER_PRODUCER) as u64);
}

// not in upstream: a child whose exporter was lost in a fork keeps dropping spans without the
// worker spinning on a wakeup it can never serve
#[test]
fn a_lost_exporter_does_not_keep_the_worker_spinning() {
    let config = Arc::new(cfg(10, 2, 30000));
    let state = State::running(&config, ExporterSlot::Lost);
    let inner = Inner::new(config, None, state);
    inner.spawn_worker().unwrap();
    for _ in 0..4 {
        inner.emit(span("s", true));
    }
    wait_until("the worker to put the wakeup down", || {
        !lock(&inner.state).wake
    });
    inner.shutdown(Duration::from_secs(5));
    let st = lock(&inner.state);
    assert_eq!((st.counters.failed, st.queue.len()), (4, 0), "written off");
}

// not in upstream (REVIEW B1): dropping the processor must not wait for an export that is
// stuck. The gate opens only after the drop returned, so a `Drop` that waited for the worker
// would never come back; the worker then finishes its flush, shuts the exporter down and ends.
#[test]
fn dropping_a_processor_never_waits_for_a_blocked_exporter() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let rec = Recorder {
        gate: Some(gate.clone()),
        ..Recorder::default()
    };
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(10, 1, 30000)).unwrap();
    p.on_end(span("blocked", true));
    wait_until("the export to block", || {
        rec.calls.load(Ordering::SeqCst) == 1
    });
    let inner = Arc::downgrade(&p.inner());
    run_bounded("dropping the processor", HANG, move || drop(p));
    assert!(!rec.shut_down.load(Ordering::SeqCst), "still exporting");
    open(&gate);
    wait_until("the exporter shutdown", || {
        rec.shut_down.load(Ordering::SeqCst)
    });
    wait_until("the worker to release the processor state", || {
        inner.upgrade().is_none()
    });
    assert_eq!(rec.names(), ["blocked"]);
}

// not in upstream (REVIEW B1): the export in flight is cancelled by the drop, so a retry
// backoff cannot keep the worker; the exporter is still shut down afterwards.
#[test]
fn dropping_a_processor_cancels_the_export_in_flight() {
    let ex = Sleepy {
        event: Arc::new((Mutex::new(false), Condvar::new())),
        sleep: Duration::from_secs(60),
        quick_calls: 0,
        calls: Arc::default(),
        interrupted: Arc::default(),
        after_shutdown_calls: Arc::default(),
        shut_down: Arc::default(),
    };
    let p = BatchSpanProcessor::new(Box::new(ex.clone()), cfg(10, 1, 30000)).unwrap();
    p.on_end(span("retrying", true));
    wait_until("the export to block", || {
        ex.calls.load(Ordering::SeqCst) == 1
    });
    run_bounded("dropping the processor", HANG, move || drop(p));
    wait_until("the exporter shutdown", || {
        ex.shut_down.load(Ordering::SeqCst)
    });
    assert!(ex.interrupted.load(Ordering::SeqCst));
}

// not in upstream: an idle processor that is dropped still flushes its queue before the worker
// ends (what Python's provider `atexit` does explicitly)
#[test]
fn dropping_an_idle_processor_flushes_the_queue_and_shuts_the_exporter_down() {
    let rec = Recorder::default();
    let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(100, 10, 30000)).unwrap();
    for _ in 0..5 {
        p.on_end(span("s", true));
    }
    drop(p);
    wait_until("the exporter shutdown", || {
        rec.shut_down.load(Ordering::SeqCst)
    });
    assert_eq!(rec.names().len(), 5);
}

// not in upstream (REVIEW H1): a fork while the exporter is checked out by another thread
// (here: blocked in an export of the "parent") must not leave the child without an exporter.
// The in-process simulation keeps the blocked thread alive, which is harmless: it works on the
// old state that the child no longer looks at.
#[test]
fn fork_during_an_in_flight_export_rebuilds_the_exporter() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let live = Recorder {
        gate: Some(gate.clone()),
        ..Recorder::default()
    };
    let replacement = Recorder {
        gate: None,
        batches: live.batches.clone(),
        ..Recorder::default()
    };
    let exporter = Rebuildable {
        live: live.clone(),
        replacement: Some(replacement.clone()),
    };
    let p = BatchSpanProcessor::new(Box::new(exporter), cfg(100, 1, 30000)).unwrap();
    p.on_end(span("parent", true));
    wait_until("the export to block", || {
        live.calls.load(Ordering::SeqCst) == 1
    });
    let old = p.inner();
    p.reinit_after_fork();
    assert_eq!(
        p.stats().discarded_at_fork,
        1,
        "the batch the parent was exporting"
    );
    for _ in 0..3 {
        p.on_end(span("child", true));
    }
    assert!(
        p.force_flush(Duration::from_secs(5)),
        "the child has an exporter"
    );
    assert_eq!(replacement.calls.load(Ordering::SeqCst), 3);
    assert_balanced(p.stats(), 4);
    p.shutdown();
    assert!(replacement.shut_down.load(Ordering::SeqCst));
    open(&gate);
    old.shutdown(Duration::from_secs(5));
}

// not in upstream: an exporter that cannot be rebuilt leaves the child without one, as before,
// and the spans are written off at shutdown instead of lingering
#[test]
fn fork_with_an_exporter_that_cannot_be_rebuilt_loses_it() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let live = Recorder {
        gate: Some(gate.clone()),
        ..Recorder::default()
    };
    let exporter = Rebuildable {
        live: live.clone(),
        replacement: None,
    };
    let p = BatchSpanProcessor::new(Box::new(exporter), cfg(100, 1, 30000)).unwrap();
    p.on_end(span("parent", true));
    wait_until("the export to block", || {
        live.calls.load(Ordering::SeqCst) == 1
    });
    let old = p.inner();
    let ((), records) = diag::capture(|| p.reinit_after_fork());
    assert!(records
        .iter()
        .any(|record| record.message.contains("has no exporter")));
    p.on_end(span("child", true));
    assert!(!p.force_flush(Duration::from_millis(10)));
    p.shutdown_with_timeout(Duration::from_millis(10));
    assert_eq!(p.stats().failed, 1);
    assert_balanced(p.stats(), 2);
    open(&gate);
    old.shutdown(Duration::from_secs(5));
}

// not in upstream: the queue and the batch in flight of the parent are counted as discarded
// in the child, which keeps the totals of the processor
#[test]
fn fork_counts_the_discarded_spans_and_keeps_the_totals() {
    let config = Arc::new(cfg(100, 10, 30000));
    let state = State::running(&config, ExporterSlot::Idle(Box::new(Recorder::default())));
    let inner = Inner::new(config.clone(), None, state);
    let p = BatchSpanProcessor {
        inner: RwLock::new(inner.clone()),
        config,
        factory: None,
    };
    for _ in 0..9 {
        p.on_end(span("parent", true));
    }
    lock(&inner.state).counters.exported = 3;
    lock(&inner.state).counters.dropped = 2;
    assert_balanced(p.stats(), 9 + 3 + 2);
    p.reinit_after_fork();
    let stats = p.stats();
    assert_eq!((stats.queue_len, stats.discarded_at_fork), (0, 9));
    assert_eq!((stats.exported, stats.dropped), (3, 2));
    assert_balanced(stats, 14);
    p.shutdown();
}

// not in upstream: producers racing the worker, failing exports and a tiny queue: every
// snapshot taken meanwhile balances, and so does the final one
#[test]
fn concurrent_producers_keep_the_books_balanced() {
    const PRODUCERS: u64 = 4;
    const PER_PRODUCER: u64 = 5_000;

    struct Flaky(u64);
    impl SpanExporter for Flaky {
        fn export(&mut self, _spans: &[Arc<SpanData>]) -> ExportResult {
            self.0 += 1;
            if self.0 % 3 == 0 {
                ExportResult::Failure
            } else {
                ExportResult::Success
            }
        }
    }

    let p = BatchSpanProcessor::new(Box::new(Flaky(0)), cfg(256, 16, 30000)).unwrap();
    let produced = Arc::new(AtomicU64::new(0));
    let producers: Vec<_> = (0..PRODUCERS)
        .map(|_| {
            let (p, produced) = (p.clone(), produced.clone());
            std::thread::spawn(move || {
                for _ in 0..PER_PRODUCER {
                    p.on_end(span("s", true));
                    produced.fetch_add(1, Ordering::SeqCst);
                }
            })
        })
        .collect();
    let observer = {
        let (p, produced) = (p.clone(), produced.clone());
        std::thread::spawn(move || {
            while produced.load(Ordering::SeqCst) < PRODUCERS * PER_PRODUCER {
                let before = produced.load(Ordering::SeqCst);
                let stats = p.stats();
                let after = produced.load(Ordering::SeqCst);
                let accounted = stats.exported
                    + stats.dropped
                    + stats.failed
                    + stats.discarded_at_fork
                    + stats.in_flight
                    + stats.queue_len;
                // a producer counts a span only after `on_end` returned
                assert!(
                    (before..=after + PRODUCERS).contains(&accounted),
                    "{stats:?} between {before} and {after}"
                );
            }
        })
    };
    for producer in producers {
        producer.join().unwrap();
    }
    observer.join().unwrap();
    p.shutdown();
    let stats = p.stats();
    assert_balanced(stats, PRODUCERS * PER_PRODUCER);
    assert_eq!(stats.queue_len + stats.in_flight, 0);
    assert!(stats.exported > 0 && stats.failed > 0 && stats.export_errors > 0);
}

// not in upstream: `force_flush` callers racing the worker and `shutdown` neither deadlock nor
// lose a span: after every round the exporter saw exactly what the books say it exported
#[test]
fn force_flush_racing_shutdown_loses_nothing() {
    const SPANS: u64 = 1_000;
    for _ in 0..20 {
        let rec = Recorder::default();
        let p = BatchSpanProcessor::new(Box::new(rec.clone()), cfg(10_000, 10, 30000)).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flushers: Vec<_> = (0..2)
            .map(|_| {
                let (p, stop) = (p.clone(), stop.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::SeqCst) {
                        p.force_flush(Duration::from_secs(30));
                        std::thread::yield_now();
                    }
                })
            })
            .collect();
        let producers: Vec<_> = (0..2)
            .map(|_| {
                let p = p.clone();
                std::thread::spawn(move || {
                    for _ in 0..SPANS / 2 {
                        p.on_end(span("s", true));
                    }
                })
            })
            .collect();
        let shutdown = {
            let (p, stop) = (p.clone(), stop.clone());
            std::thread::spawn(move || {
                for producer in producers {
                    producer.join().unwrap();
                }
                p.shutdown();
                stop.store(true, Ordering::SeqCst);
            })
        };
        run_bounded("the flush/shutdown race", HANG, move || {
            shutdown.join().unwrap();
            for flusher in flushers {
                flusher.join().unwrap();
            }
        });
        let stats = p.stats();
        assert_balanced(stats, SPANS);
        assert_eq!(
            (stats.exported, stats.failed, stats.dropped),
            (SPANS, 0, 0),
            "{stats:?}"
        );
        assert_eq!(rec.names().len() as u64, SPANS);
        assert!(rec.shut_down.load(Ordering::SeqCst));
        assert!(
            !p.force_flush(Duration::from_secs(1)),
            "flush after shutdown"
        );
    }
}
