// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Routes `rustotel_core::diag` to `logging.getLogger(<name>)`.
//!
//! A pyclass borrow must never be held across a call into Python (a logging handler may touch
//! the same span). Code that mutates a span runs inside [`guarded`]: diagnostics emitted on that
//! thread meanwhile are queued and logged, in order, once the outermost guard (declared outside
//! the borrow) drops. Diagnostics from threads that hold no borrow are logged immediately.
//!
//! Threads of the core log from their own thread, not from a Python one; [`mark_shutdown`]
//! keeps them from calling into a finalising interpreter.

use crate::cache::cache;
use pyo3::prelude::*;
use rustotel_core::diag::Level;
use std::cell::{Cell, RefCell};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static PY_ALIVE: AtomicBool = AtomicBool::new(true);
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
/// Bumped by each fork child, see [`after_fork_child`].
static FORK_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Longest [`mark_shutdown`] waits for a `logging` call started by another thread.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);
const SHUTDOWN_POLL: Duration = Duration::from_millis(1);

struct Deferred {
    level: Level,
    logger: String,
    message: String,
}

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static DEFERRED: RefCell<Vec<Deferred>> = const { RefCell::new(Vec::new()) };
}

/// Installs the `logging` bridge as the core's diagnostics handler (module import).
pub fn install() {
    rustotel_core::diag::set_handler(Box::new(|level, logger, message| {
        if DEPTH.get() > 0 {
            DEFERRED.with_borrow_mut(|queue| {
                queue.push(Deferred {
                    level,
                    logger: logger.to_owned(),
                    message: message.to_owned(),
                });
            });
        } else {
            emit(level, logger, message);
        }
    }));
}

/// Counts a thread between the liveness check and the end of its `logging` call, so
/// [`mark_shutdown`] can wait for it.
struct InFlight {
    generation: u64,
}

impl InFlight {
    fn enter() -> InFlight {
        // SeqCst on both sides: either this thread sees the flag cleared, or `mark_shutdown`
        // sees this thread counted
        IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
        InFlight {
            generation: FORK_GENERATION.load(Ordering::SeqCst),
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        // a fork reset the count: this thread (the forking one) is no longer counted
        if FORK_GENERATION.load(Ordering::SeqCst) == self.generation {
            IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Called last at interpreter exit (`atexit`): from then on diagnostics go to stderr, and when
/// it returns no thread is inside, or can still enter, a `logging` call.
///
/// Threads of the core (the batch worker) log through `Python::attach`, which is only sound
/// while the interpreter is alive: the check and the attach cannot be made atomic, so instead
/// this waits, with the GIL released so a thread blocked on it can finish, for the calls that
/// passed the check. The wait is bounded ([`SHUTDOWN_WAIT`]): a logging handler that never
/// returns must not hang the exit.
#[pyfunction(name = "_mark_shutdown")]
pub fn mark_shutdown(py: Python<'_>) {
    PY_ALIVE.store(false, Ordering::SeqCst);
    py.detach(|| {
        let deadline = Instant::now() + SHUTDOWN_WAIT;
        while IN_FLIGHT.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(SHUTDOWN_POLL);
        }
    });
}

/// In the forked child no other thread exists: calls that were in flight in the parent are gone.
pub fn after_fork_child() {
    FORK_GENERATION.fetch_add(1, Ordering::SeqCst);
    IN_FLIGHT.store(0, Ordering::SeqCst);
}

fn level_no(level: Level) -> u32 {
    match level {
        Level::Debug => 10,
        Level::Info => 20,
        Level::Warning => 30,
        Level::Error => 40,
    }
}

fn to_stderr(level: Level, logger: &str, message: &str) {
    // a closed stderr must not turn a diagnostic into a panic
    let _ = writeln!(
        std::io::stderr(),
        "[rustotel {level:?}] {logger}: {message}"
    );
}

fn emit(level: Level, logger: &str, message: &str) {
    let _in_flight = InFlight::enter();
    if !PY_ALIVE.load(Ordering::SeqCst) {
        return to_stderr(level, logger, message);
    }
    Python::attach(|py| {
        let logged = cache(py).and_then(|c| {
            c.logging
                .bind(py)
                .call_method1("getLogger", (logger,))?
                .call_method1("log", (level_no(level), message))
        });
        if logged.is_err() {
            to_stderr(level, logger, message);
        }
    });
}

struct Guard;

impl Guard {
    fn new() -> Guard {
        DEPTH.set(DEPTH.get() + 1);
        Guard
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let outer = DEPTH.get() - 1;
        if outer > 0 {
            DEPTH.set(outer);
            return;
        }
        // Stay "inside" while flushing: a handler that triggers more diagnostics queues them
        // behind the pending ones instead of overtaking them.
        loop {
            let pending = DEFERRED.take();
            if pending.is_empty() {
                break;
            }
            for d in pending {
                emit(d.level, &d.logger, &d.message);
            }
        }
        DEPTH.set(0);
    }
}

/// Runs `f` (which may borrow a pyclass and call into the core), deferring its diagnostics
/// until `f` returned and its borrows are released.
pub fn guarded<R>(f: impl FnOnce() -> R) -> R {
    let _guard = Guard::new();
    f()
}
