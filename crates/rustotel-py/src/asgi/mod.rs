// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! The ASGI server instrumentation (`opentelemetry-instrumentation-asgi`, with the route naming
//! of the FastAPI and Starlette instrumentations) over the native tracer.
//!
//! One request costs the stock middleware about 70 µs of Python; here the scope is read, the
//! attributes derived, the server span started and the `receive`/`send` events traced without
//! running Python code of the instrumentation. Spans, attributes, metrics and context handling
//! are the stock ones: [`start`] is `OpenTelemetryMiddleware.__call__` up to the call of the
//! application, [`wrappers`] and [`awaitable`] are `_get_otel_receive` / `_get_otel_send`,
//! [`request`] is its `finally` block. A scope of a shape that is not modelled (see [`scope`]) is
//! served by the stock middleware instead.

mod api;
mod awaitable;
mod capture;
mod compat;
mod config;
mod details;
mod exclude;
mod getter;
mod hooks;
mod matcher;
mod metrics;
mod request;
mod routes;
mod scope;
mod start;
mod status;
mod wrappers;

use pyo3::prelude::*;
use rustotel_core::Value;
use rustotel_http::AttrValue;

use config::mode_from;
pub(crate) use config::AsgiCore;

/// Registers the classes of this module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<AsgiCore>()?;
    m.add_class::<request::Request>()?;
    m.add_class::<wrappers::ReceiveProxy>()?;
    m.add_class::<wrappers::SendProxy>()?;
    m.add_class::<awaitable::Traced>()?;
    m.add_class::<getter::AsgiGetter>()?;
    m.add_class::<details::RouteDetails>()?;
    m.add_function(wrap_pyfunction!(compat::collect_request_attributes, m)?)?;
    Ok(())
}

/// A span attribute value of the semantic-convention derivation.
pub(super) fn attr_to_value(value: &AttrValue<'_>) -> Value {
    match value {
        AttrValue::Str(text) => Value::String(text.to_string()),
        AttrValue::Int(number) => Value::Int(*number),
    }
}

/// `OTEL_PYTHON_INSTRUMENTATION_HTTP_CAPTURE_ALL_METHODS`, read per request like the stock
/// `sanitize_method` does.
pub(super) fn capture_all_methods() -> bool {
    rustotel_http::capture_all_methods_from_env()
}

/// `int(text)`: `None` when Python raises `ValueError`.
pub(super) fn python_int(py: Python<'_>, text: &str) -> PyResult<Option<i64>> {
    use rustotel_http::{int_from_python_str, PythonInt};
    match int_from_python_str(text) {
        PythonInt::Value(value) => Ok(Some(value)),
        PythonInt::NotAnInteger => Ok(None),
        PythonInt::NeedsPython => match api::api(py)?.builtins(py).call_method1("int", (text,)) {
            Ok(value) => value.extract().map(Some),
            Err(err) if err.is_instance_of::<pyo3::exceptions::PyValueError>(py) => Ok(None),
            Err(err) => Err(err),
        },
    }
}
