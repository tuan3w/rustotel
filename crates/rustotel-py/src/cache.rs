// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Python objects of the opentelemetry API/SDK that the native module needs, resolved once.
//!
//! The cache is a process-wide [`PyOnceLock`]. That is sound because the module declares
//! `gil_used = true` and PyO3 refuses to import it into a second interpreter, so exactly one
//! interpreter ever sees these objects; extension modules are not re-initialised by
//! `importlib.reload`.

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyString};

/// The runtime context when it is the stock `ContextVarsRuntimeContext`: its
/// `get_current`/`attach`/`detach` are one `ContextVar` call each, so they are made directly.
/// Anything else goes through the API functions.
pub struct Runtime {
    /// The namespace of `opentelemetry.context` and the name of `_RUNTIME_CONTEXT` in it: a
    /// runtime context that was replaced since is not this one.
    pub namespace: Py<PyDict>,
    pub key: Py<PyString>,
    pub object: Py<PyAny>,
    /// `get`, `set` and `reset` of the `ContextVar`.
    pub get: Py<PyAny>,
    pub set: Py<PyAny>,
    pub reset: Py<PyAny>,
}

pub struct Cache {
    pub span_context: Py<PyAny>,
    pub trace_flags: Py<PyAny>,
    pub trace_state: Py<PyAny>,
    pub default_trace_state: Py<PyAny>,
    pub non_recording_span: Py<PyAny>,
    pub trace_span_abc: Py<PyAny>,
    pub status: Py<PyAny>,
    /// `SpanKind(0..=4)`, in the order of the Python enum values.
    pub span_kinds: [Py<PyAny>; 5],
    /// `StatusCode(0..=2)`, in the order of the Python enum values.
    pub status_codes: [Py<PyAny>; 3],
    pub context_cls: Py<PyAny>,
    pub span_key: Py<PyAny>,
    pub get_current: Py<PyAny>,
    pub attach: Py<PyAny>,
    pub detach: Py<PyAny>,
    pub runtime: Option<Runtime>,
    pub sequence_abc: Py<PyAny>,
    pub mapping_abc: Py<PyAny>,
    /// `object.__str__` and `object.__repr__`, to tell whether a type defines its own.
    pub object_str: Py<PyAny>,
    pub object_repr: Py<PyAny>,
    pub format_exception: Py<PyAny>,
    pub compat: Py<PyModule>,
    pub logging: Py<PyModule>,
}

static CACHE: PyOnceLock<Cache> = PyOnceLock::new();

/// The cache, built on first use; fails when `opentelemetry` cannot be imported.
pub fn cache(py: Python<'_>) -> PyResult<&'static Cache> {
    CACHE.get_or_try_init(py, || build(py))
}

fn member(cls: &Bound<'_, PyAny>, value: u8) -> PyResult<Py<PyAny>> {
    Ok(cls.call1((value,))?.unbind())
}

fn build(py: Python<'_>) -> PyResult<Cache> {
    let trace = py.import("opentelemetry.trace")?;
    let span_mod = py.import("opentelemetry.trace.span")?;
    let status_mod = py.import("opentelemetry.trace.status")?;
    let context_mod = py.import("opentelemetry.context")?;
    let runtime = context_mod.getattr("_RUNTIME_CONTEXT")?;
    let stock_runtime = py
        .import("opentelemetry.context.contextvars_context")?
        .getattr("ContextVarsRuntimeContext")?;
    let direct = if runtime.get_type().is(&stock_runtime) {
        let var = runtime.getattr("_current_context")?;
        Some(Runtime {
            namespace: context_mod
                .getattr("__dict__")?
                .cast_into::<PyDict>()?
                .unbind(),
            key: PyString::intern(py, "_RUNTIME_CONTEXT").unbind(),
            get: var.getattr("get")?.unbind(),
            set: var.getattr("set")?.unbind(),
            reset: var.getattr("reset")?.unbind(),
            object: runtime.unbind(),
        })
    } else {
        None
    };
    let kind = trace.getattr("SpanKind")?;
    let code = status_mod.getattr("StatusCode")?;
    Ok(Cache {
        span_context: span_mod.getattr("SpanContext")?.unbind(),
        trace_flags: span_mod.getattr("TraceFlags")?.unbind(),
        trace_state: span_mod.getattr("TraceState")?.unbind(),
        default_trace_state: span_mod.getattr("DEFAULT_TRACE_STATE")?.unbind(),
        non_recording_span: span_mod.getattr("NonRecordingSpan")?.unbind(),
        trace_span_abc: span_mod.getattr("Span")?.unbind(),
        status: status_mod.getattr("Status")?.unbind(),
        span_kinds: [
            member(&kind, 0)?,
            member(&kind, 1)?,
            member(&kind, 2)?,
            member(&kind, 3)?,
            member(&kind, 4)?,
        ],
        status_codes: [member(&code, 0)?, member(&code, 1)?, member(&code, 2)?],
        context_cls: py
            .import("opentelemetry.context.context")?
            .getattr("Context")?
            .unbind(),
        span_key: trace.getattr("_SPAN_KEY")?.unbind(),
        get_current: context_mod.getattr("get_current")?.unbind(),
        attach: context_mod.getattr("attach")?.unbind(),
        detach: context_mod.getattr("detach")?.unbind(),
        runtime: direct,
        sequence_abc: py.import("collections.abc")?.getattr("Sequence")?.unbind(),
        mapping_abc: py.import("collections.abc")?.getattr("Mapping")?.unbind(),
        object_str: py.get_type::<PyAny>().getattr("__str__")?.unbind(),
        object_repr: py.get_type::<PyAny>().getattr("__repr__")?.unbind(),
        format_exception: py
            .import("traceback")?
            .getattr("format_exception")?
            .unbind(),
        compat: py.import("rustotel._compat")?.unbind(),
        logging: py.import("logging")?.unbind(),
    })
}
