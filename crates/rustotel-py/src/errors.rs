// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Python exceptions raised by callbacks (samplers, id generators) that run inside the Rust
//! core, whose traits cannot return them.
//!
//! The callback stores the exception here and returns a harmless placeholder; the Python-facing
//! caller (`Tracer.start_span`) takes it right after the core call returns and raises it. Only
//! the first exception of a call is kept.

use pyo3::PyErr;
use std::cell::RefCell;

thread_local! {
    static PENDING: RefCell<Option<PyErr>> = const { RefCell::new(None) };
}

pub fn set_pending(err: PyErr) {
    PENDING.with_borrow_mut(|pending| {
        pending.get_or_insert(err);
    });
}

pub fn take_pending() -> Option<PyErr> {
    PENDING.take()
}
