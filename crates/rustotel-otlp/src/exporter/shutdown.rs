// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The `threading.Event` of the Python exporter (`_shutdown_in_progress`): a latch that also
//! wakes a sleeping retry backoff.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct ShutdownSignal {
    set: Mutex<bool>,
    cv: Condvar,
}

impl ShutdownSignal {
    /// The flag is a `bool` assigned in one statement, so a panic while the lock is held cannot
    /// leave it inconsistent: poisoning is ignored instead of cascading the panic.
    fn lock(&self) -> MutexGuard<'_, bool> {
        self.set.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_set(&self) -> bool {
        *self.lock()
    }

    /// Sets the flag and wakes every waiter. Returns `true` when this call set it.
    pub(crate) fn set(&self) -> bool {
        let mut flag = self.lock();
        let first = !*flag;
        *flag = true;
        self.cv.notify_all();
        first
    }

    /// `Event.wait(timeout)`: sleeps until the flag is set or `timeout` passes; returns the flag.
    pub(crate) fn wait(&self, timeout: Duration) -> bool {
        let (flag, _) = self
            .cv
            .wait_timeout_while(self.lock(), timeout, |set| !*set)
            .unwrap_or_else(PoisonError::into_inner);
        *flag
    }
}

/// Interrupts a retry backoff of an [`OtlpHttpExporter`](crate::OtlpHttpExporter) or an
/// [`OtlpGrpcExporter`](crate::OtlpGrpcExporter) from another thread, like calling `shutdown()`
/// while Python's `export` sleeps.
#[derive(Clone)]
pub struct ShutdownHandle(pub(crate) Arc<ShutdownSignal>);

impl ShutdownHandle {
    /// Marks the exporter as shut down and wakes a sleeping retry. The in-flight attempt, if any,
    /// still completes; the next `export` returns `Failure`.
    pub fn signal(&self) {
        self.0.set();
    }
}
