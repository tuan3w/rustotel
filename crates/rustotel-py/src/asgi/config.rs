// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! `AsgiCore`: the configuration of one `OpenTelemetryMiddleware` and its `begin` entry point.

use super::capture::HeaderCapture;
use super::details::Details;
use super::exclude::Excluded;
use super::metrics::{Instruments, Metrics};
use super::start::{begin, Begin};
use crate::tracer::Tracer;
use pyo3::prelude::*;
use pyo3::types::PyTuple;
use rustotel_http::StabilityMode;
use std::sync::Mutex;

/// Everything fixed when the middleware is built, plus the state the stock middleware keeps on
/// the instance.
pub(super) struct Settings {
    pub tracer: Py<Tracer>,
    pub mode: StabilityMode,
    pub details: Details,
    pub excluded: Excluded,
    pub capture: HeaderCapture,
    pub server_request_hook: Option<Py<PyAny>>,
    pub client_request_hook: Option<Py<PyAny>>,
    pub client_response_hook: Option<Py<PyAny>>,
    pub exclude_receive: bool,
    pub exclude_send: bool,
    pub metrics: Metrics,
    /// The `ASGIGetter` handed to propagators.
    pub getter: Py<PyAny>,
    /// The `ASGISetter` handed to the global response propagator.
    pub setter: Py<PyAny>,
    /// The size of the last response that announced one: the stock middleware keeps it on the
    /// instance, so concurrent and later requests report it too.
    pub content_length: Mutex<Option<i64>>,
    /// The global text map last found to be the default composite propagator.
    pub default_textmap: Mutex<Option<Py<PyAny>>>,
}

/// `(server_request_hook, client_request_hook, client_response_hook)`.
type Hooks = (Option<Py<PyAny>>, Option<Py<PyAny>>, Option<Py<PyAny>>);

#[pyclass(name = "AsgiCore", module = "rustotel._native", frozen)]
pub struct AsgiCore {
    settings: Settings,
}

impl AsgiCore {
    pub(super) fn settings(&self) -> &Settings {
        &self.settings
    }
}

pub(super) fn mode_from(name: &str) -> PyResult<StabilityMode> {
    match name {
        "default" => Ok(StabilityMode::Default),
        "http" => Ok(StabilityMode::Http),
        "http/dup" => Ok(StabilityMode::HttpDup),
        other => Err(pyo3::exceptions::PyValueError::new_err(format!(
            "unknown semantic convention mode {other:?}"
        ))),
    }
}

fn instruments(tuple: &Bound<'_, PyTuple>) -> PyResult<Instruments> {
    let optional = |i: usize| -> PyResult<Option<Py<PyAny>>> {
        let item = tuple.get_item(i)?;
        Ok((!item.is_none()).then(|| item.unbind()))
    };
    Ok(Instruments {
        duration_old: optional(0)?,
        duration_new: optional(1)?,
        response_size_old: optional(2)?,
        response_size_new: optional(3)?,
        request_size_old: optional(4)?,
        request_size_new: optional(5)?,
        active_requests: tuple.get_item(6)?.unbind(),
    })
}

#[pymethods]
impl AsgiCore {
    /// `instruments` is `(duration_old, duration_new, response_size_old, response_size_new,
    /// request_size_old, request_size_new, active_requests)`, the stock instruments (`None` for
    /// the ones the mode does not create).
    #[new]
    #[pyo3(signature = (*, tracer, meter, mode, details, excluded_urls, hooks,
        capture_request, capture_response, capture_sanitize, exclude_spans, instruments,
        getter, setter))]
    #[allow(
        clippy::too_many_arguments,
        reason = "one keyword per option of the middleware"
    )]
    fn new(
        py: Python<'_>,
        tracer: Py<Tracer>,
        meter: &Bound<'_, PyAny>,
        mode: &str,
        details: Option<&Bound<'_, PyAny>>,
        excluded_urls: Option<&Bound<'_, PyAny>>,
        hooks: Hooks,
        capture_request: Option<Vec<String>>,
        capture_response: Option<Vec<String>>,
        capture_sanitize: Vec<String>,
        exclude_spans: (bool, bool),
        instruments: &Bound<'_, PyTuple>,
        getter: Py<PyAny>,
        setter: Py<PyAny>,
    ) -> PyResult<Self> {
        let mode = mode_from(mode)?;
        let capture = HeaderCapture::new(capture_request, capture_response, capture_sanitize);
        capture.compile_sanitizer(py)?;
        Ok(AsgiCore {
            settings: Settings {
                tracer,
                mode,
                details: Details::from_py(details),
                excluded: Excluded::from_py(py, excluded_urls)?,
                capture,
                server_request_hook: hooks.0,
                client_request_hook: hooks.1,
                client_response_hook: hooks.2,
                exclude_receive: exclude_spans.0,
                exclude_send: exclude_spans.1,
                metrics: Metrics::new(py, meter, self::instruments(instruments)?, mode)?,
                getter,
                setter,
                content_length: Mutex::new(None),
                default_textmap: Mutex::new(None),
            },
        })
    }

    /// Starts serving a request.
    ///
    /// Returns `None` when the request is not instrumented (the application is called as is),
    /// `NotImplemented` when the scope has a shape only the stock instrumentation serves, and
    /// otherwise the request to run the application with.
    fn begin<'py>(
        slf: &Bound<'py, Self>,
        scope: &Bound<'py, PyAny>,
        receive: &Bound<'py, PyAny>,
        send: &Bound<'py, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        Ok(match begin(slf, scope, receive, send)? {
            Begin::PassThrough => py.None(),
            Begin::Stock => py.NotImplemented(),
            Begin::Serve(request) => request.into_any(),
        })
    }
}
