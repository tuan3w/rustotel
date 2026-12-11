// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Poison-tolerant lock access.
//!
//! Every lock in this crate guards a value that is replaced or read as a whole (a Python handle,
//! a list of `Arc`s, an `Option` that is taken once), never a multi-step invariant. A panic in
//! another thread therefore cannot leave it half-updated, and recovering the guard keeps one
//! panic from cascading into a `PoisonError` panic on every later call from Python.

use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

pub trait MutexExt<T> {
    /// Locks, ignoring poisoning.
    fn lock_recover(&self) -> MutexGuard<'_, T>;
}

impl<T> MutexExt<T> for Mutex<T> {
    fn lock_recover(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub trait RwLockExt<T> {
    /// Read-locks, ignoring poisoning.
    fn read_recover(&self) -> RwLockReadGuard<'_, T>;
    /// Write-locks, ignoring poisoning.
    fn write_recover(&self) -> RwLockWriteGuard<'_, T>;
}

impl<T> RwLockExt<T> for RwLock<T> {
    fn read_recover(&self) -> RwLockReadGuard<'_, T> {
        self.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write_recover(&self) -> RwLockWriteGuard<'_, T> {
        self.write().unwrap_or_else(|e| e.into_inner())
    }
}
