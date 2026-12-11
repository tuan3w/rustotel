// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! The state of one instrumented request and its end-of-request work.

use super::api::detach;
use super::config::{AsgiCore, Settings};
use super::getter::first_content_length;
use super::metrics::{Live, Outcome};
use super::python_int;
use super::scope::decode_header;
use super::status::recording;
use super::wrappers::{ReceiveProxy, SendProxy};
use crate::span::{end_impl, handle_exception, Span};
use crate::sync::MutexExt;
use pyo3::exceptions::PyException;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// The context tokens of a request: the extracted context (server spans only) and the one that
/// makes the span current.
#[derive(Default)]
pub(super) struct Tokens {
    pub outer: Option<Py<PyAny>>,
    pub inner: Option<Py<PyAny>>,
}

/// One request served by the native path, between `begin` and `finish`.
#[pyclass(name = "AsgiRequest", module = "rustotel._native", frozen)]
pub struct Request {
    pub(super) core: Py<AsgiCore>,
    pub(super) scope: Py<PyAny>,
    pub(super) receive: Py<PyAny>,
    pub(super) send: Py<PyAny>,
    pub(super) span: Py<PyAny>,
    /// The server span's name, the prefix of its child spans' names.
    pub(super) name: String,
    pub(super) scope_type: &'static str,
    pub(super) is_server: bool,
    pub(super) live: Option<Live>,
    pub(super) start: Instant,
    pub(super) tokens: Mutex<Tokens>,
    /// Set by an `http.response.start` that announces trailers; see the stock `otel_send`.
    pub(super) expecting_trailers: AtomicBool,
    pub(super) finished: AtomicBool,
}

impl Request {
    pub(super) fn settings<'a>(&'a self, py: Python<'a>) -> &'a Settings {
        self.core.bind(py).get().settings()
    }

    /// The name of an event span of this request: `"<server span name> <scope type> <event>"`.
    pub(super) fn event_span_name(&self, event: &str) -> String {
        let mut name =
            String::with_capacity(self.name.len() + self.scope_type.len() + event.len() + 2);
        name.push_str(&self.name);
        name.push(' ');
        name.push_str(self.scope_type);
        name.push(' ');
        name.push_str(event);
        name
    }

    pub(super) fn is_http(&self) -> bool {
        self.scope_type == "http"
    }
}

#[pymethods]
impl Request {
    /// The `receive` callable to give the application.
    #[getter]
    fn receive(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let request = slf.get();
        if request.settings(py).exclude_receive {
            return Ok(request.receive.clone_ref(py));
        }
        Ok(Bound::new(py, ReceiveProxy::new(slf.clone().unbind()))?
            .into_any()
            .unbind())
    }

    /// The `send` callable to give the application.
    #[getter]
    fn send(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        Ok(Bound::new(slf.py(), SendProxy::new(slf.clone().unbind()))?
            .into_any()
            .unbind())
    }

    /// What `trace.use_span` does with an exception that left the application.
    pub(super) fn record_exception(
        &self,
        py: Python<'_>,
        exception: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        if !exception.is_instance_of::<PyException>() {
            return Ok(());
        }
        match recording(self.span.bind(py)) {
            Some(span) => handle_exception(&span, exception, false),
            None => Ok(()),
        }
    }

    /// The end of the request: metrics, context restore, span end. Runs once.
    pub(super) fn finish(&self, py: Python<'_>) -> PyResult<()> {
        if self.finished.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let (inner, outer) = {
            let mut tokens = self.tokens.lock_recover();
            (tokens.inner.take(), tokens.outer.take())
        };
        if let Some(token) = inner {
            detach(py, token.bind(py))?;
        }
        let metrics = self.record_metrics(py);
        if let Some(token) = outer {
            detach(py, token.bind(py))?;
        }
        let ended = match self.span.bind(py).cast::<Span>() {
            Ok(span) if span.borrow().is_recording() => end_impl(span, None),
            _ => Ok(()),
        };
        metrics.and(ended)
    }

    fn record_metrics(&self, py: Python<'_>) -> PyResult<()> {
        let (true, Some(live)) = (self.is_http(), &self.live) else {
            return Ok(());
        };
        let settings = self.settings(py);
        let scope = self.scope.bind(py);
        let span_ctx = super::api::context_with_span(py, None, self.span.bind(py))?;
        let response_size = *settings.content_length.lock_recover();
        let request_size = match first_content_length(scope)? {
            Some(value) => python_int(py, &decode_header(&value)?)?,
            None => None,
        };
        settings.metrics.finish(
            py,
            live,
            &span_ctx,
            Outcome {
                seconds: self.start.elapsed().as_secs_f64(),
                target: target_attribute(scope)?.as_deref(),
                response_size,
                request_size,
            },
        )
    }
}

/// `_collect_target_attribute`: the route template of the matched FastAPI route, if any.
fn target_attribute(scope: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    let py = scope.py();
    let scope = scope.cast::<PyDict>()?;
    let Some(route) = scope.get_item(intern!(py, "route"))? else {
        return Ok(None);
    };
    let Ok(format) = route.getattr(intern!(py, "path_format")) else {
        return Ok(None);
    };
    if !format.is_truthy()? {
        return Ok(None);
    }
    let root_path = match scope.get_item(intern!(py, "root_path"))? {
        Some(root) => root.str()?.to_string(),
        None => String::new(),
    };
    Ok(Some(format!("{root_path}{}", format.str()?)))
}
