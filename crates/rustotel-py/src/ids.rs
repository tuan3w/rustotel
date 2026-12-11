// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `IdGenerator` bridge for Python generator objects (the stock `RandomIdGenerator` is replaced
//! by the native one in `rustotel/_convert.py`).

use crate::errors::set_pending;
use pyo3::prelude::*;
use rustotel_core::IdGenerator;

/// Calls `generate_trace_id`/`generate_span_id`/`is_trace_id_random` of a Python object. An
/// exception is stored with [`set_pending`] and the call yields the valid id `1`, which
/// `Tracer.start_span` never uses because it raises the stored exception first.
pub struct PyIdGenerator {
    obj: Py<PyAny>,
}

impl PyIdGenerator {
    pub fn new(obj: Py<PyAny>) -> Self {
        Self { obj }
    }

    fn generate<T>(&self, method: &str) -> T
    where
        T: for<'py> FromPyObjectOwned<'py> + From<u8>,
    {
        Python::attach(|py| {
            let id = self
                .obj
                .bind(py)
                .call_method0(method)
                .and_then(|id| id.extract::<T>().map_err(Into::into));
            id.unwrap_or_else(|err| {
                set_pending(err);
                T::from(1)
            })
        })
    }
}

impl IdGenerator for PyIdGenerator {
    fn generate_span_id(&self) -> u64 {
        self.generate("generate_span_id")
    }

    fn generate_trace_id(&self) -> u128 {
        self.generate("generate_trace_id")
    }

    /// A generator without the method counts as not random (the stock `IdGenerator` default).
    fn is_trace_id_random(&self) -> bool {
        Python::attach(|py| {
            let Ok(method) = self.obj.bind(py).getattr("is_trace_id_random") else {
                return false;
            };
            method
                .call0()
                .and_then(|random| random.is_truthy())
                .unwrap_or_else(|err| {
                    set_pending(err);
                    false
                })
        })
    }
}
