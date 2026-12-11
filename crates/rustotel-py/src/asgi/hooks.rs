// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! `server_request_hook`, `client_request_hook` and `client_response_hook`.

use pyo3::exceptions::PyException;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::PyTuple;

/// Calls `hook(span, *rest)` like the stock `failsafe` wrapper: an exception the hook raises is
/// recorded on the span instead of propagating (a `BaseException` still propagates).
pub(super) fn call_hook(
    py: Python<'_>,
    hook: &Py<PyAny>,
    span: &Bound<'_, PyAny>,
    rest: &[&Bound<'_, PyAny>],
) -> PyResult<()> {
    let args: Vec<&Bound<'_, PyAny>> = std::iter::once(span).chain(rest.iter().copied()).collect();
    let args = PyTuple::new(py, args)?;
    match hook.bind(py).call1(args) {
        Ok(_) => Ok(()),
        Err(err) if err.is_instance_of::<PyException>(py) => {
            span.call_method1(intern!(py, "record_exception"), (err.value(py),))?;
            Ok(())
        }
        Err(err) => Err(err),
    }
}
