// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Ports `BatchSpanProcessor` (`sdk/trace/export/__init__.py:143-288`) and `BatchProcessor`
//! (`sdk/_shared_internal/__init__.py`), opentelemetry-python 1.44.0.
//!
//! # Design
//!
//! One `std::thread` worker drains a bounded queue and calls the exporter. Producers
//! ([`on_end`](SpanProcessor::on_end)) never wait for I/O: when the queue is full the OLDEST
//! span is dropped and counted (`deque(maxlen)` + `appendleft` in Python).
//!
//! * **One lock, one invariant.** All mutable state is in `State` behind a single mutex. No
//!   code holds two locks at once (the fork hook only `try_lock`s), so there is no lock order
//!   to respect. `State::wake` means "the queue holds a full batch and the worker has not taken
//!   it yet": it is set by the producer that fills the batch and cleared by whoever drains the
//!   queue below one batch, in the same critical section, so a wakeup can neither be lost nor
//!   linger.
//! * **The exporter is checked out** while a thread exports (the Python `_export_lock`), so
//!   the worker and a `force_flush` caller serialise, and `shutdown` cannot interrupt an
//!   in-flight export: it asks the exporter's [`cancel_handle`](SpanExporter::cancel_handle) to
//!   cut it short and leaves the exporter shutdown to the thread that returns it.
//! * **Shutdown** is `Inner::request_shutdown` (reject new spans, wake the worker) plus, for
//!   [`shutdown_with_timeout`](BatchSpanProcessor::shutdown_with_timeout), a wait for the worker
//!   up to the timeout. The worker performs the final flush before it exits, writes off what it
//!   could not export and shuts the exporter down on its way out; once the timeout is exceeded
//!   it stops starting exports. **Dropping** the processor does only the non-blocking half (and
//!   cancels an export in flight): nothing a caller holds waits for the worker.
//! * **Accounting.** Every counter changes under the state lock in the same critical section
//!   that moves the spans, so `stats()` always balances (see [`BatchStats`]).
//! * **Containment.** A panic of the exporter is caught and counted as a failed export; the
//!   whole export loop is guarded as well, so the exporter is always returned, and
//!   `WorkerExit` marks the worker finished even if it unwinds.
//! * **Fork.** [`after_fork_child`] re-creates, for every live processor (global `Weak`
//!   registry), the whole `Inner` (state, mutex, condvars, thread handle) with an empty queue
//!   and a fresh worker. In the child only the forking thread exists, so any lock may be held
//!   by a thread that is gone: the old state is only ever `try_lock`ed to salvage the exporter
//!   and the counters and is never unlocked. An exporter that was checked out by a vanished
//!   thread is rebuilt from the exporter's [`factory`](SpanExporter::factory).
//!
//! Deviations from Python: `force_flush` runs in the caller's thread and honours its timeout
//! (sdk issue 4568), `export_timeout` is parsed but unused (as in Python), and the counters of
//! [`BatchStats`] are an addition. See `porting/core-b.md`.

mod config;
#[cfg(test)]
mod tests;

pub use config::{
    BatchConfig, OTEL_BSP_EXPORT_TIMEOUT, OTEL_BSP_MAX_EXPORT_BATCH_SIZE, OTEL_BSP_MAX_QUEUE_SIZE,
    OTEL_BSP_SCHEDULE_DELAY,
};

use crate::diag::{self, Level};
use crate::error::ConfigError;
use crate::export::{CancelHandle, ExportResult, ExporterFactory, SpanExporter};
use crate::guard::{
    catch, lock, read, try_lock, try_write, wait, wait_timeout, wait_timeout_while,
};
use crate::processor::SpanProcessor;
use crate::span::SpanData;
use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SHARED_LOGGER: &str = "opentelemetry.sdk._shared_internal";
const WORKER_NAME: &str = "OtelBatchSpanRecordProcessor";
/// Largest queue that is allocated up front (the producer never reallocates below it).
const PREALLOCATED_QUEUE: usize = 64 * 1024;
/// Largest batch buffer the worker allocates up front.
const PREALLOCATED_BATCH: usize = 4096;
/// `BatchProcessor.shutdown` default `timeout_millis`.
const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(30000);
/// `DuplicateFilter` window of `_shared_internal`.
const DUPLICATE_WINDOW_SECS: u64 = 20;

/// Why a [`BatchSpanProcessor`] could not be created.
#[derive(Debug)]
#[non_exhaustive]
pub enum BatchError {
    /// The configuration violates `_validate_arguments`.
    InvalidConfig(ConfigError),
    /// The operating system refused to start the worker thread.
    SpawnWorker(std::io::Error),
}

impl fmt::Display for BatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BatchError::InvalidConfig(error) => error.fmt(f),
            BatchError::SpawnWorker(error) => {
                write!(f, "unable to start the batch worker thread: {error}")
            }
        }
    }
}

impl std::error::Error for BatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BatchError::InvalidConfig(error) => Some(error),
            BatchError::SpawnWorker(error) => Some(error),
        }
    }
}

impl From<ConfigError> for BatchError {
    fn from(error: ConfigError) -> Self {
        BatchError::InvalidConfig(error)
    }
}

/// Counters of one processor (not in the Python SDK), read as one consistent snapshot. Every
/// accepted span is in exactly one place:
/// `exported + dropped + failed + discarded_at_fork + in_flight + queue_len` equals the number
/// of spans [`on_end`](SpanProcessor::on_end) accepted (sampled, before shutdown). The counters
/// survive a fork, so the identity holds over the lifetime of the object.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BatchStats {
    /// Spans handed to an exporter call that returned `Success`.
    pub exported: u64,
    /// Spans evicted from a full queue (the oldest one is dropped).
    pub dropped: u64,
    /// Spans lost to an export that returned `Failure` or panicked, and spans written off
    /// because the worker left or the shutdown timeout ran out before they could be exported.
    pub failed: u64,
    /// Spans that were queued or being exported in the parent when a fork created this
    /// process's copy of the processor; the child never exports them.
    pub discarded_at_fork: u64,
    /// Export calls that returned `Failure` or panicked.
    pub export_errors: u64,
    /// Longest the queue has been.
    pub queue_high_water: u64,
    /// Spans taken off the queue by an export that has not returned yet.
    pub in_flight: u64,
    /// Spans waiting in the queue now.
    pub queue_len: u64,
}

/// `BatchExportStrategy`: how many batches one `_export` call may send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Strategy {
    /// Until the queue is empty.
    All,
    /// While a full batch is queued.
    WhileBatchExceedsThreshold,
    /// One batch even if it is not full, then while a full batch is queued.
    AtLeastOneBatch,
}

/// Where the exporter is.
enum ExporterSlot {
    /// Available.
    Idle(Box<dyn SpanExporter>),
    /// Checked out by the thread that is exporting.
    Busy,
    /// Gone: it was checked out by a thread that does not exist in a forked child.
    Lost,
}

impl ExporterSlot {
    /// Checks the exporter out; `None` when it is busy or lost.
    fn take(&mut self) -> Option<Box<dyn SpanExporter>> {
        match std::mem::replace(self, ExporterSlot::Busy) {
            ExporterSlot::Idle(exporter) => Some(exporter),
            other => {
                *self = other;
                None
            }
        }
    }
}

/// Progress of `exporter.shutdown()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExporterShutdown {
    NotRequested,
    /// `shutdown` found the exporter checked out: whoever returns it shuts it down.
    Deferred,
    Done,
}

/// Monotonic counters of one processor. They change under the state lock together with the
/// queue they describe, so a snapshot always balances.
#[derive(Clone, Copy, Debug, Default)]
struct Counters {
    exported: u64,
    dropped: u64,
    failed: u64,
    discarded_at_fork: u64,
    export_errors: u64,
    high_water: u64,
}

struct State {
    /// Oldest at the front.
    queue: VecDeque<Arc<SpanData>>,
    exporter: ExporterSlot,
    exporter_shutdown: ExporterShutdown,
    /// `_worker_awaken.is_set()`; implies `queue.len() >= max_export_batch_size`.
    wake: bool,
    /// `shutdown()` was called: spans are rejected and the worker exits.
    shutdown: bool,
    /// When `shutdown` was called: the point after which the final flush starts no export.
    flush_deadline: Option<Instant>,
    /// The shutdown timeout ran out: no export is started any more.
    shutdown_timeout_exceeded: bool,
    /// The worker thread returned (or never existed).
    worker_finished: bool,
    /// Spans taken off the queue by an export that has not returned yet.
    in_flight: u64,
    counters: Counters,
}

impl State {
    fn running(config: &BatchConfig, exporter: ExporterSlot) -> State {
        State {
            queue: VecDeque::with_capacity(config.max_queue_size.min(PREALLOCATED_QUEUE)),
            exporter,
            exporter_shutdown: ExporterShutdown::NotRequested,
            wake: false,
            shutdown: false,
            flush_deadline: None,
            shutdown_timeout_exceeded: false,
            worker_finished: false,
            in_flight: 0,
            counters: Counters::default(),
        }
    }

    fn with_counters(mut self, counters: Counters) -> State {
        self.counters = counters;
        self
    }

    /// The state of a processor that was shut down before the fork that created it.
    fn stopped(mut self, exporter_shutdown: ExporterShutdown) -> State {
        self.shutdown = true;
        self.shutdown_timeout_exceeded = true;
        self.worker_finished = true;
        self.exporter_shutdown = exporter_shutdown;
        self
    }

    /// `_should_export_batch`.
    fn should_export_batch(
        &self,
        config: &BatchConfig,
        strategy: Strategy,
        iteration: usize,
    ) -> bool {
        if self.queue.is_empty() || self.shutdown_timeout_exceeded {
            return false;
        }
        if self.queue.len() >= config.max_export_batch_size {
            return true;
        }
        match strategy {
            Strategy::All => true,
            Strategy::AtLeastOneBatch => iteration == 0,
            Strategy::WhileBatchExceedsThreshold => false,
        }
    }

    /// Moves the oldest batch into `buf`, restores the `wake` invariant and accounts the batch
    /// as in flight until [`export_batch`](Inner::export_batch) resolves it.
    fn take_batch(&mut self, config: &BatchConfig, buf: &mut Vec<Arc<SpanData>>) {
        let count = config.max_export_batch_size.min(self.queue.len());
        buf.clear();
        buf.extend(self.queue.drain(..count));
        self.in_flight = count_of(buf.len());
        if self.queue.len() < config.max_export_batch_size {
            self.wake = false;
        }
    }

    /// Writes off the spans that are still queued once nothing can export them any more (the
    /// worker is leaving, the exporter is lost or the shutdown timeout ran out).
    fn write_off_queue(&mut self) {
        self.counters.failed += count_of(self.queue.len());
        self.queue.clear();
        self.wake = false;
    }
}

/// What a forked child keeps of the parent's [`Inner`].
struct Survivor {
    exporter: Option<Box<dyn SpanExporter>>,
    shutdown: bool,
    exporter_shutdown: ExporterShutdown,
    counters: Counters,
}

/// What one step of the export loop decided.
enum Step {
    /// A batch was moved into the buffer.
    Batch,
    /// Nothing (more) to export.
    Done,
    /// The deadline passed before the queue was drained.
    DeadlineExceeded,
}

/// `DuplicateFilter` of `_shared_internal`: the same (level, message) is logged at most once per
/// window, and only consecutive duplicates are suppressed.
#[derive(Default)]
struct DuplicateFilter {
    last: Option<(Level, String, u64)>,
}

impl DuplicateFilter {
    /// Whether `message` is to be logged in `window`.
    fn admit(&mut self, level: Level, message: &str, window: u64) -> bool {
        if matches!(&self.last, Some((l, m, w)) if *l == level && m == message && *w == window) {
            return false;
        }
        self.last = Some((level, message.to_owned(), window));
        true
    }
}

/// The current `DuplicateFilter` window.
fn current_window() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() / DUPLICATE_WINDOW_SECS)
        .unwrap_or(0)
}

struct Inner {
    config: Arc<BatchConfig>,
    /// `SpanExporter::cancel_handle`, taken before the exporter went to the worker.
    cancel: Option<CancelHandle>,
    state: Mutex<State>,
    /// The worker sleeps here (`_worker_awaken.wait`).
    worker_cv: Condvar,
    /// Signalled when the exporter is returned and when the worker finishes.
    export_cv: Condvar,
    /// Never held together with `state`.
    duplicates: Mutex<DuplicateFilter>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

/// A queue length as a counter (`usize` is at most 64 bits wide on every supported target).
fn count_of(len: usize) -> u64 {
    len as u64
}

/// Waits on `condvar` until it is notified or `deadline` passes (`None`: no deadline). The
/// flag is `false` when the deadline had already passed and nothing was waited for; the caller
/// re-checks its condition either way.
fn wait_until<'a>(
    condvar: &Condvar,
    guard: MutexGuard<'a, State>,
    deadline: Option<Instant>,
) -> (MutexGuard<'a, State>, bool) {
    let Some(deadline) = deadline else {
        return (wait(condvar, guard), true);
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return (guard, false);
    }
    (wait_timeout(condvar, guard, remaining), true)
}

fn shut_down(exporter: &mut dyn SpanExporter) {
    if let Err(message) = catch(|| exporter.shutdown()) {
        diag::error(
            SHARED_LOGGER,
            &format!("Exception while shutting down the exporter.\n{message}"),
        );
    }
}

impl Inner {
    fn new(config: Arc<BatchConfig>, cancel: Option<CancelHandle>, state: State) -> Arc<Inner> {
        Arc::new(Inner {
            config,
            cancel,
            state: Mutex::new(state),
            worker_cv: Condvar::new(),
            export_cv: Condvar::new(),
            duplicates: Mutex::new(DuplicateFilter::default()),
            worker: Mutex::new(None),
        })
    }

    /// Starts the worker thread. On failure the worker is marked finished so that `shutdown`
    /// does not wait for a thread that never existed.
    fn spawn_worker(self: &Arc<Self>) -> std::io::Result<()> {
        let inner = self.clone();
        let spawned = std::thread::Builder::new()
            .name(WORKER_NAME.into())
            .spawn(move || worker(inner));
        match spawned {
            Ok(handle) => {
                *lock(&self.worker) = Some(handle);
                Ok(())
            }
            Err(error) => {
                lock(&self.state).worker_finished = true;
                Err(error)
            }
        }
    }

    /// Logs through the processor's `DuplicateFilter`.
    fn log_filtered(&self, level: Level, message: &str) {
        self.log_in_window(level, message, current_window());
    }

    fn log_in_window(&self, level: Level, message: &str, window: u64) {
        if lock(&self.duplicates).admit(level, message, window) {
            diag::log(level, SHARED_LOGGER, message);
        }
    }

    /// `BatchProcessor.emit`.
    fn emit(&self, span: Arc<SpanData>) {
        let mut st = lock(&self.state);
        if st.shutdown {
            drop(st);
            self.log_filtered(Level::Info, "Shutdown called, ignoring Span.");
            return;
        }
        let evicted = if st.queue.len() >= self.config.max_queue_size {
            st.counters.dropped += 1;
            st.queue.pop_front()
        } else {
            None
        };
        st.queue.push_back(span);
        st.counters.high_water = st.counters.high_water.max(count_of(st.queue.len()));
        let wake_worker = st.queue.len() >= self.config.max_export_batch_size && !st.wake;
        st.wake |= wake_worker;
        drop(st);
        if wake_worker {
            self.worker_cv.notify_one();
        }
        if evicted.is_some() {
            drop(evicted);
            self.log_filtered(Level::Warning, "Queue full, dropping Span.");
        }
    }

    /// Blocks until the worker has something to do: the strategy for the next export, or
    /// `None` on shutdown. A full batch (`wake`) or the end of the schedule delay ends the wait;
    /// spurious wakeups are absorbed by the condition.
    fn wait_for_work(&self) -> Option<Strategy> {
        let mut st = lock(&self.state);
        if !st.shutdown && !st.wake {
            st = wait_timeout_while(&self.worker_cv, st, self.config.schedule_delay, |s| {
                !s.wake && !s.shutdown
            });
        }
        if st.shutdown {
            None
        } else if st.wake {
            Some(Strategy::WhileBatchExceedsThreshold)
        } else {
            Some(Strategy::AtLeastOneBatch)
        }
    }

    /// Checks the exporter out (the `_export_lock`), waiting for the thread that holds it.
    /// `None` when it was lost in a fork or `deadline` passed first.
    fn acquire_exporter(&self, deadline: Option<Instant>) -> Option<Box<dyn SpanExporter>> {
        let mut st = lock(&self.state);
        loop {
            if let Some(exporter) = st.exporter.take() {
                return Some(exporter);
            }
            if matches!(st.exporter, ExporterSlot::Lost) {
                return None;
            }
            let (guard, waited) = wait_until(&self.export_cv, st, deadline);
            if !waited {
                return None;
            }
            st = guard;
        }
    }

    /// Returns the exporter; when `shutdown` found it checked out, shuts it down first.
    fn release_exporter(&self, mut exporter: Box<dyn SpanExporter>) {
        let mut st = lock(&self.state);
        if st.exporter_shutdown == ExporterShutdown::Deferred {
            st.exporter_shutdown = ExporterShutdown::Done;
            drop(st);
            shut_down(&mut *exporter);
            st = lock(&self.state);
        }
        st.exporter = ExporterSlot::Idle(exporter);
        drop(st);
        self.export_cv.notify_all();
    }

    /// `_export(strategy)`: exports batches as `strategy` allows. `false` when it stopped early
    /// (deadline passed, exporter lost). `buf` is reused between batches.
    fn export(
        &self,
        strategy: Strategy,
        deadline: Option<Instant>,
        buf: &mut Vec<Arc<SpanData>>,
    ) -> bool {
        let Some(mut exporter) = self.acquire_exporter(deadline) else {
            return false;
        };
        let completed = catch(|| self.export_batches(&mut *exporter, strategy, deadline, buf));
        self.release_exporter(exporter);
        completed.unwrap_or_else(|message| {
            self.fail_in_flight();
            diag::error(
                SHARED_LOGGER,
                &format!("Unexpected panic in the batch export loop.\n{message}"),
            );
            false
        })
    }

    /// Accounts the batch of an export loop that unwound before resolving it.
    fn fail_in_flight(&self) {
        let mut st = lock(&self.state);
        st.counters.failed += st.in_flight;
        st.in_flight = 0;
    }

    fn export_batches(
        &self,
        exporter: &mut dyn SpanExporter,
        strategy: Strategy,
        deadline: Option<Instant>,
        buf: &mut Vec<Arc<SpanData>>,
    ) -> bool {
        let mut iteration = 0usize;
        loop {
            match self.next_batch(strategy, deadline, iteration, buf) {
                Step::Batch => {
                    iteration += 1;
                    self.export_batch(exporter, buf);
                    buf.clear();
                }
                Step::Done => return true,
                Step::DeadlineExceeded => return false,
            }
        }
    }

    fn next_batch(
        &self,
        strategy: Strategy,
        deadline: Option<Instant>,
        iteration: usize,
        buf: &mut Vec<Arc<SpanData>>,
    ) -> Step {
        let mut st = lock(&self.state);
        if !st.should_export_batch(&self.config, strategy, iteration) {
            return Step::Done;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Step::DeadlineExceeded;
        }
        st.take_batch(&self.config, buf);
        Step::Batch
    }

    fn export_batch(&self, exporter: &mut dyn SpanExporter, batch: &[Arc<SpanData>]) {
        let outcome = catch(|| exporter.export(batch));
        let spans = count_of(batch.len());
        {
            let mut st = lock(&self.state);
            st.in_flight = 0;
            match outcome {
                Ok(ExportResult::Success) => st.counters.exported += spans,
                Ok(ExportResult::Failure) | Err(_) => {
                    st.counters.export_errors += 1;
                    st.counters.failed += spans;
                }
            }
        }
        if let Err(message) = outcome {
            self.log_filtered(
                Level::Error,
                &format!("Exception while exporting Span.\n{message}"),
            );
        }
    }

    /// The non-blocking half of every shutdown: rejects new spans, wakes the worker and tells
    /// it when to stop starting exports. `false` when a shutdown had begun already.
    fn request_shutdown(&self, flush_deadline: Option<Instant>) -> bool {
        {
            let mut st = lock(&self.state);
            if st.shutdown {
                return false;
            }
            st.shutdown = true;
            st.flush_deadline = flush_deadline;
        }
        self.worker_cv.notify_all();
        true
    }

    /// `BatchProcessor.shutdown(timeout_millis)`; the first call wins, later ones return at
    /// once.
    fn shutdown(&self, timeout: Duration) {
        let deadline = Instant::now().checked_add(timeout);
        if !self.request_shutdown(deadline) {
            return;
        }
        let finished = self.wait_for_worker(deadline);
        self.reap_worker(finished);
        self.shut_down_exporter();
    }

    /// The shutdown of a processor nobody can call any more: it never waits. The worker flushes
    /// what it can within the default shutdown timeout and shuts the exporter down on its way
    /// out; an export in flight is cancelled so that a retry backoff cannot keep the worker.
    fn shutdown_detached(&self) {
        if !self.request_shutdown(Instant::now().checked_add(DEFAULT_SHUTDOWN_TIMEOUT)) {
            return;
        }
        if matches!(lock(&self.state).exporter, ExporterSlot::Busy) {
            self.cancel_export();
        }
    }

    /// `self._worker_thread.join(timeout)`: waits for the worker to finish its final flush.
    /// Afterwards no export is started any more and what is left in the queue is written off.
    /// Returns whether the worker finished.
    fn wait_for_worker(&self, deadline: Option<Instant>) -> bool {
        let mut st = lock(&self.state);
        while !st.worker_finished {
            let (guard, waited) = wait_until(&self.export_cv, st, deadline);
            st = guard;
            if !waited {
                break;
            }
        }
        st.shutdown_timeout_exceeded = true;
        if !st.worker_finished {
            st.write_off_queue();
        }
        st.worker_finished
    }

    /// Joins a finished worker. An unfinished one is detached (dropping the handle): it ends by
    /// itself once its in-flight export returns, Python's "shutdown does not kill the thread".
    fn reap_worker(&self, finished: bool) {
        let Some(handle) = lock(&self.worker).take() else {
            return;
        };
        if finished && handle.join().is_err() {
            diag::error(SHARED_LOGGER, "The batch worker thread panicked.");
        }
    }

    /// `exporter.shutdown()`, or, when an export is in flight, the request for the thread that
    /// owns the exporter to do it plus a cancel of that export (the Python
    /// `exporter.shutdown()` interrupts a running export).
    fn shut_down_exporter(&self) {
        let mut st = lock(&self.state);
        if st.exporter_shutdown == ExporterShutdown::Done {
            return;
        }
        if let Some(mut exporter) = st.exporter.take() {
            st.exporter_shutdown = ExporterShutdown::Done;
            drop(st);
            shut_down(&mut *exporter);
            lock(&self.state).exporter = ExporterSlot::Idle(exporter);
            self.export_cv.notify_all();
        } else if matches!(st.exporter, ExporterSlot::Busy) {
            st.exporter_shutdown = ExporterShutdown::Deferred;
            drop(st);
            self.cancel_export();
        }
    }

    fn cancel_export(&self) {
        let Some(cancel) = &self.cancel else {
            return;
        };
        if let Err(message) = catch(|| cancel()) {
            diag::error(
                SHARED_LOGGER,
                &format!("Exception while cancelling the export.\n{message}"),
            );
        }
    }

    /// `BatchProcessor.force_flush`: `false` after shutdown or when `timeout` ran out before the
    /// queue drained. The export runs in the calling thread.
    fn force_flush(&self, timeout: Duration) -> bool {
        if lock(&self.state).shutdown {
            return false;
        }
        let deadline = Instant::now().checked_add(timeout);
        self.export(Strategy::All, deadline, &mut Vec::new())
    }

    /// What the worker does on its way out: the final flush, then the write-off of whatever it
    /// could not export and the shutdown of the exporter (when no caller of `shutdown` does).
    fn finish(&self, buf: &mut Vec<Arc<SpanData>>) {
        let deadline = lock(&self.state).flush_deadline;
        self.export(Strategy::All, deadline, buf);
        lock(&self.state).write_off_queue();
        self.shut_down_exporter();
    }

    /// Takes what survives in a forked child. The old state is only `try_lock`ed: its lock may
    /// belong to a thread that does not exist here, and it is never unlocked.
    fn survive_fork(&self) -> Survivor {
        let Some(mut st) = try_lock(&self.state) else {
            return Survivor {
                exporter: None,
                shutdown: false,
                exporter_shutdown: ExporterShutdown::NotRequested,
                counters: Counters::default(),
            };
        };
        let counters = Counters {
            discarded_at_fork: st.counters.discarded_at_fork
                + count_of(st.queue.len())
                + st.in_flight,
            ..st.counters
        };
        Survivor {
            exporter: st.exporter.take(),
            shutdown: st.shutdown,
            exporter_shutdown: st.exporter_shutdown,
            counters,
        }
    }
}

/// Marks the worker as finished even when it unwinds.
struct WorkerExit(Arc<Inner>);

impl Drop for WorkerExit {
    fn drop(&mut self) {
        lock(&self.0.state).worker_finished = true;
        self.0.export_cv.notify_all();
    }
}

/// `BatchProcessor.worker`: sleeps until a batch is full or the schedule delay ends, exports,
/// and flushes everything once on shutdown.
fn worker(inner: Arc<Inner>) {
    let _exit = WorkerExit(inner.clone());
    let mut buf = Vec::with_capacity(inner.config.max_export_batch_size.min(PREALLOCATED_BATCH));
    while let Some(strategy) = inner.wait_for_work() {
        if !inner.export(strategy, None, &mut buf) {
            // Without a deadline `export` stops early only when the exporter is lost (a fork
            // took it away; the queue cannot be drained) or its loop panicked: the wakeup must
            // not stay raised or the worker would spin on it.
            lock(&inner.state).wake = false;
        }
    }
    inner.finish(&mut buf);
}

/// `BatchSpanProcessor`: queues finished sampled spans and exports them in batches from a
/// worker thread. Dropping the last handle starts the shutdown without waiting for it.
pub struct BatchSpanProcessor {
    /// Replaced wholesale after a fork; locked only to clone the `Arc` (never across work).
    inner: RwLock<Arc<Inner>>,
    config: Arc<BatchConfig>,
    /// Builds the exporter of a forked child that lost the parent's one.
    factory: Option<ExporterFactory>,
}

/// Every live processor, for [`after_fork_child`]. Dead entries are pruned on registration.
static REGISTRY: Mutex<Vec<Weak<BatchSpanProcessor>>> = Mutex::new(Vec::new());

fn register(processor: &Arc<BatchSpanProcessor>) {
    let mut registry = lock(&REGISTRY);
    registry.retain(|weak| weak.strong_count() > 0);
    registry.push(Arc::downgrade(processor));
}

impl BatchSpanProcessor {
    /// Validates `config` (`_validate_arguments`) and starts the worker thread. The processor is
    /// shared (`Arc`) because the fork hook keeps a weak reference to it.
    pub fn new(
        exporter: Box<dyn SpanExporter>,
        config: BatchConfig,
    ) -> Result<Arc<Self>, BatchError> {
        config.validate()?;
        let config = Arc::new(config);
        let cancel = exporter.cancel_handle();
        let factory = exporter.factory();
        let state = State::running(&config, ExporterSlot::Idle(exporter));
        let inner = Inner::new(config.clone(), cancel, state);
        inner.spawn_worker().map_err(BatchError::SpawnWorker)?;
        let processor = Arc::new(BatchSpanProcessor {
            inner: RwLock::new(inner),
            config,
            factory,
        });
        register(&processor);
        Ok(processor)
    }

    /// `BatchSpanProcessor(exporter)` with every parameter from the `OTEL_BSP_*` environment.
    pub fn from_env(exporter: Box<dyn SpanExporter>) -> Result<Arc<Self>, BatchError> {
        BatchSpanProcessor::new(exporter, BatchConfig::from_env()?)
    }

    /// The parameters the processor was created with.
    pub fn config(&self) -> &BatchConfig {
        &self.config
    }

    fn inner(&self) -> Arc<Inner> {
        read(&self.inner).clone()
    }

    /// A consistent snapshot of the counters.
    pub fn stats(&self) -> BatchStats {
        let inner = self.inner();
        let st = lock(&inner.state);
        BatchStats {
            exported: st.counters.exported,
            dropped: st.counters.dropped,
            failed: st.counters.failed,
            discarded_at_fork: st.counters.discarded_at_fork,
            export_errors: st.counters.export_errors,
            queue_high_water: st.counters.high_water,
            in_flight: st.in_flight,
            queue_len: count_of(st.queue.len()),
        }
    }

    /// `shutdown(timeout_millis)`: stops accepting spans, lets the worker flush the queue and
    /// waits at most `timeout` for it, then shuts the exporter down (once an export in flight
    /// has returned, if there is one). A second call returns at once.
    ///
    /// Like Python, a collector that is down keeps the final flush (its retries) running until
    /// `timeout`: the processor cannot tell a retrying export from a slow healthy one, and
    /// cancelling early would lose the queue of a healthy collector. Only when the timeout
    /// expires is the export in flight cancelled.
    pub fn shutdown_with_timeout(&self, timeout: Duration) {
        self.inner().shutdown(timeout);
    }

    /// Replaces the whole inner state in a forked child (see the module docs).
    fn reinit_after_fork(&self) {
        let Some(mut current) = try_write(&self.inner) else {
            diag::error(
                SHARED_LOGGER,
                "fork: BatchSpanProcessor lock is held, processor not re-initialised",
            );
            return;
        };
        let old = current.clone();
        let survivor = old.survive_fork();
        if let Some(mut worker) = try_lock(&old.worker) {
            // the old worker does not exist in this process: forget its handle
            drop(worker.take());
        }
        let (exporter, cancel) =
            self.exporter_for_child(&old, survivor.exporter, survivor.shutdown);
        let state = State::running(
            &self.config,
            exporter.map_or(ExporterSlot::Lost, ExporterSlot::Idle),
        )
        .with_counters(survivor.counters);
        let state = if survivor.shutdown {
            state.stopped(survivor.exporter_shutdown)
        } else {
            state
        };
        let new = Inner::new(self.config.clone(), cancel, state);
        if !survivor.shutdown {
            if let Err(error) = new.spawn_worker() {
                diag::error(
                    SHARED_LOGGER,
                    &format!("unable to restart the batch worker thread after fork: {error}"),
                );
            }
        }
        *current = new;
    }

    /// The exporter (and its cancel handle) a forked child continues with: the parent's, when
    /// it was idle at the fork, else a fresh one from the factory. `None` when the exporter was
    /// checked out by a thread that does not exist here and cannot be rebuilt.
    fn exporter_for_child(
        &self,
        old: &Inner,
        survived: Option<Box<dyn SpanExporter>>,
        shutdown: bool,
    ) -> (Option<Box<dyn SpanExporter>>, Option<CancelHandle>) {
        if let Some(mut exporter) = survived {
            if let Err(message) = catch(|| exporter.after_fork_child()) {
                diag::error(
                    SHARED_LOGGER,
                    &format!("Exception in the exporter's fork hook.\n{message}"),
                );
            }
            return (Some(exporter), old.cancel.clone());
        }
        if shutdown {
            return (None, None);
        }
        match self.rebuild_exporter() {
            Some(exporter) => {
                let cancel = exporter.cancel_handle();
                (Some(exporter), cancel)
            }
            None => {
                diag::error(
                    SHARED_LOGGER,
                    "fork during an in-flight export: the child's BatchSpanProcessor has no exporter and drops its spans",
                );
                (None, None)
            }
        }
    }

    fn rebuild_exporter(&self) -> Option<Box<dyn SpanExporter>> {
        let factory = self.factory.as_ref()?;
        catch(|| factory()).unwrap_or_else(|message| {
            diag::error(
                SHARED_LOGGER,
                &format!("Exception while rebuilding the exporter after fork.\n{message}"),
            );
            None
        })
    }
}

impl SpanProcessor for BatchSpanProcessor {
    fn has_lifecycle_hooks(&self) -> bool {
        false
    }

    /// Unsampled spans are ignored. Never blocks on I/O: see the module docs.
    fn on_end(&self, span: Arc<SpanData>) {
        if !span.context.trace_flags.sampled() {
            return;
        }
        self.inner().emit(span);
    }

    /// [`shutdown_with_timeout`](BatchSpanProcessor::shutdown_with_timeout) with the default
    /// 30 s.
    fn shutdown(&self) {
        self.shutdown_with_timeout(DEFAULT_SHUTDOWN_TIMEOUT);
    }

    /// Exports everything queued in the calling thread (waiting for an export in flight in the
    /// worker); `false` after shutdown or when `timeout` expired first.
    fn force_flush(&self, timeout: Duration) -> bool {
        self.inner().force_flush(timeout)
    }
}

impl Drop for BatchSpanProcessor {
    /// Starts the shutdown and returns at once, so that dropping the last handle (with the GIL
    /// held, in the Python binding) cannot stall the caller on an exporter that is retrying.
    /// The worker, which owns the state, finishes the job within the default shutdown timeout
    /// and ends; call [`shutdown`](SpanProcessor::shutdown) to wait for it.
    fn drop(&mut self) {
        self.inner().shutdown_detached();
    }
}

/// Re-initialises every live [`BatchSpanProcessor`] in a forked child: new locks, empty queue,
/// fresh worker thread (`os.register_at_fork(after_in_child=...)`). Call it once in the child,
/// right after `fork()`; the Python package does so through `os.register_at_fork`.
pub fn after_fork_child() {
    let Some(registry) = try_lock(&REGISTRY) else {
        diag::error(
            SHARED_LOGGER,
            "fork: batch processor registry lock is held, processors not re-initialised",
        );
        return;
    };
    let live: Vec<Arc<BatchSpanProcessor>> = registry.iter().filter_map(Weak::upgrade).collect();
    drop(registry);
    for processor in &live {
        processor.reinit_after_fork();
    }
}
