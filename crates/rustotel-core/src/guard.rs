// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Poison-tolerant locking and panic containment for the crate.
//!
//! Python has no lock poisoning and swallows the exceptions of user callbacks (exporters,
//! detectors, processors) with a log line. The helpers here give the Rust port the same
//! behaviour: a panic inside a critical section must not turn every later span into a panic.
//!
//! Recovering a poisoned lock (`PoisonError::into_inner`) is sound for every lock in this crate
//! because each critical section either only moves plain data in or out of the protected value
//! or calls code that cannot leave it half-updated; none of them runs user callbacks.

use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{
    Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    TryLockError,
};
use std::time::Duration;

/// `Mutex::lock`, ignoring poisoning.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `Mutex::try_lock`, ignoring poisoning; `None` when the lock is held.
pub(crate) fn try_lock<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// `RwLock::read`, ignoring poisoning.
pub(crate) fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// `RwLock::write`, ignoring poisoning.
pub(crate) fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

/// `RwLock::try_write`, ignoring poisoning; `None` when the lock is held.
pub(crate) fn try_write<T>(lock: &RwLock<T>) -> Option<RwLockWriteGuard<'_, T>> {
    match lock.try_write() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// `Condvar::wait`, ignoring poisoning. Spurious wakeups are the caller's business: re-check
/// the condition in a loop.
pub(crate) fn wait<'a, T>(condvar: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    condvar.wait(guard).unwrap_or_else(PoisonError::into_inner)
}

/// `Condvar::wait_timeout`, ignoring poisoning and the timeout flag: callers re-check the
/// condition and their own deadline.
pub(crate) fn wait_timeout<'a, T>(
    condvar: &Condvar,
    guard: MutexGuard<'a, T>,
    timeout: Duration,
) -> MutexGuard<'a, T> {
    condvar
        .wait_timeout(guard, timeout)
        .unwrap_or_else(PoisonError::into_inner)
        .0
}

/// `Condvar::wait_timeout_while`, ignoring poisoning: waits until `condition` is false or
/// `timeout` has elapsed in total.
pub(crate) fn wait_timeout_while<'a, T>(
    condvar: &Condvar,
    guard: MutexGuard<'a, T>,
    timeout: Duration,
    condition: impl FnMut(&mut T) -> bool,
) -> MutexGuard<'a, T> {
    condvar
        .wait_timeout_while(guard, timeout, condition)
        .unwrap_or_else(PoisonError::into_inner)
        .0
}

/// Runs `f`; a panic becomes `Err` with the panic message (`"panic"` for a payload that is
/// neither `&str` nor `String`).
///
/// `AssertUnwindSafe` is justified by the callers: they either discard the state `f` touched or
/// keep using a user object whose own invariants are the user's concern, exactly like a
/// Python exporter that raised.
pub(crate) fn catch<R>(f: impl FnOnce() -> R) -> Result<R, String> {
    catch_unwind(AssertUnwindSafe(f)).map_err(|payload| panic_message(&*payload))
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catch_returns_the_value_or_the_panic_message() {
        assert_eq!(catch(|| 7), Ok(7));
        assert_eq!(catch(|| -> () { panic!("static") }), Err("static".into()));
        assert_eq!(
            catch(|| -> () { panic!("{}", String::from("formatted")) }),
            Err("formatted".into())
        );
        assert_eq!(
            catch(|| -> () { std::panic::panic_any(5_u8) }),
            Err("panic".into())
        );
    }

    #[test]
    fn poisoned_locks_are_recovered() {
        let mutex = Mutex::new(1);
        let _ = catch(|| {
            let _held = mutex.lock().unwrap();
            panic!("poison");
        });
        assert!(mutex.is_poisoned());
        assert_eq!(*lock(&mutex), 1);
        assert!(try_lock(&mutex).is_some());
    }
}
