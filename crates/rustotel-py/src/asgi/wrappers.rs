// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! The `receive` and `send` callables the application is given (`_get_otel_receive`,
//! `_get_otel_send`).

use super::api::{api, attach, context_with_span, current_context, detach};
use super::awaitable::Traced;
use super::capture::Direction;
use super::getter::first_content_length;
use super::hooks::call_hook;
use super::python_int;
use super::request::Request;
use super::scope::{decode_header, ScopeError};
use super::status::{recording, Resolved};
use crate::span::{end_impl, Span};
use crate::sync::MutexExt;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use rustotel_core::{SpanKind, Value};
use std::borrow::Cow;
use std::sync::atomic::Ordering;

/// `receive` for the application: every call is traced as a `... receive` event span.
#[pyclass(name = "AsgiReceive", module = "rustotel._native", frozen)]
pub struct ReceiveProxy {
    request: Py<Request>,
}

impl ReceiveProxy {
    pub(super) fn new(request: Py<Request>) -> Self {
        ReceiveProxy { request }
    }
}

#[pymethods]
impl ReceiveProxy {
    fn __call__(&self, py: Python<'_>) -> PyResult<Traced> {
        Ok(Traced::receive(self.request.clone_ref(py)))
    }
}

/// `send` for the application: records the response on the server span, traces every call as a
/// `... send` event span and ends the server span after the last message of the response.
#[pyclass(name = "AsgiSend", module = "rustotel._native", frozen)]
pub struct SendProxy {
    request: Py<Request>,
}

impl SendProxy {
    pub(super) fn new(request: Py<Request>) -> Self {
        SendProxy { request }
    }
}

fn headers_error(err: ScopeError) -> PyErr {
    match err {
        ScopeError::Python(err) => err,
        ScopeError::Unusual => pyo3::exceptions::PyTypeError::new_err(
            "ASGI headers must be a list of (name, value) pairs of bytes",
        ),
    }
}

#[pymethods]
impl SendProxy {
    fn __call__(&self, py: Python<'_>, message: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let request = self.request.get();
        let settings = request.settings(py);
        let kind = message.get_item(intern!(py, "type"))?;
        let kind = kind.extract::<Cow<'_, str>>()?;
        let status_code = match &*kind {
            "http.response.start" => Some(message.get_item(intern!(py, "status"))?),
            "websocket.send" => Some(200_i64.into_pyobject(py)?.into_any()),
            _ => None,
        }
        .filter(|code| code.is_truthy().unwrap_or(true));
        let resolved = status_code
            .as_ref()
            .map(|code| Resolved::new(py, code, settings.mode))
            .transpose()?;
        if !settings.exclude_send {
            send_event(py, request, message, &kind, resolved.as_ref())?;
        }
        server_response(py, request, message, resolved.as_ref())?;
        inject_response_headers(py, request, message)?;
        note_content_length(py, request, message)?;

        let awaitable = request.send.bind(py).call1((message,))?;
        if matches!(&*kind, "http.response.body" | "http.response.trailers") {
            let traced = Traced::after_send(
                self.request.clone_ref(py),
                message.clone().unbind(),
                awaitable.unbind(),
            );
            return Ok(Bound::new(py, traced)?.into_any().unbind());
        }
        Ok(awaitable.unbind())
    }
}

/// `_set_send_span`: the `... send` event span of one message.
///
/// Without a `client_response_hook` nothing can observe the span while it exists, so it is
/// recorded in one step without a Python span object; otherwise it is current while the hook
/// runs.
fn send_event(
    py: Python<'_>,
    request: &Request,
    message: &Bound<'_, PyAny>,
    kind: &str,
    resolved: Option<&Resolved>,
) -> PyResult<()> {
    let settings = request.settings(py);
    let ctx = current_context(py)?;
    let name = request.event_span_name("send");
    let tracer = settings.tracer.bind(py).get();
    let recording = if settings.client_response_hook.is_none() && tracer.instant_capable() {
        let mut attributes = Vec::with_capacity(1 + resolved.map_or(0, |r| r.attributes.len()));
        attributes.push(("asgi.event.type".to_owned(), Value::String(kind.to_owned())));
        if let Some(resolved) = resolved {
            attributes.extend(resolved.owned_attributes());
        }
        let status = resolved.map(|r| r.status.clone());
        tracer.record_instant(py, name, ctx.as_any(), attributes, status)?
    } else {
        let span = tracer.start_native(
            py,
            Cow::Owned(name),
            SpanKind::Internal,
            ctx.as_any(),
            Vec::new(),
        )?;
        if let Some(hook) = &settings.client_response_hook {
            let token = attach(py, &context_with_span(py, Some(&ctx), &span)?)?;
            let called = call_hook(py, hook, &span, &[request.scope.bind(py), message]);
            detach(py, &token)?;
            called?;
        }
        let recording = recording(&span).is_some();
        if let Some(native) = super::status::recording(&span) {
            Span::with_core(&native, |s| {
                s.set_attribute("asgi.event.type", Value::String(kind.to_owned()));
            })?;
            if let Some(resolved) = resolved {
                resolved.apply(&span)?;
            }
        }
        if let Ok(native) = span.cast::<Span>() {
            if native.borrow().is_recording() {
                end_impl(native, None)?;
            }
        }
        recording
    };
    if recording && kind == "http.response.start" {
        let trailers = message
            .call_method1(intern!(py, "get"), (intern!(py, "trailers"), false))?
            .is_truthy()?;
        request
            .expecting_trailers
            .store(trailers, Ordering::Release);
    }
    Ok(())
}

/// `_set_server_span`: response headers and status on the server span, status in the metrics.
fn server_response(
    py: Python<'_>,
    request: &Request,
    message: &Bound<'_, PyAny>,
    resolved: Option<&Resolved>,
) -> PyResult<()> {
    let settings = request.settings(py);
    let span = request.span.bind(py);
    if request.is_server
        && settings.capture.captures(Direction::Response)
        && message.contains(intern!(py, "headers"))?
    {
        if let Some(native) = recording(span) {
            let headers = message.call_method1(intern!(py, "get"), (intern!(py, "headers"),))?;
            let attributes = settings
                .capture
                .attributes(py, Direction::Response, Some(&headers))
                .map_err(headers_error)?;
            if !attributes.is_empty() {
                Span::with_core(&native, |s| s.set_attributes(attributes))?;
            }
        }
    }
    if let Some(resolved) = resolved {
        resolved.apply(span)?;
        if let Some(live) = &request.live {
            settings
                .metrics
                .apply_status(py, live, &resolved.attributes)?;
        }
    }
    Ok(())
}

/// The global response propagator injects its headers into the message.
fn inject_response_headers(
    py: Python<'_>,
    request: &Request,
    message: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let Some(propagator) = api(py)?.response_propagator(py)? else {
        return Ok(());
    };
    let kwargs = PyDict::new(py);
    kwargs.set_item(
        intern!(py, "context"),
        context_with_span(py, None, request.span.bind(py))?,
    )?;
    kwargs.set_item(intern!(py, "setter"), request.settings(py).setter.bind(py))?;
    propagator.call_method(intern!(py, "inject"), (message,), Some(&kwargs))?;
    Ok(())
}

/// The first `content-length` of the message becomes the response size the metrics record.
fn note_content_length(
    py: Python<'_>,
    request: &Request,
    message: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let Some(first) = first_content_length(message)? else {
        return Ok(());
    };
    if let Some(size) = python_int(py, &decode_header(&first)?)? {
        *request.settings(py).content_length.lock_recover() = Some(size);
    }
    Ok(())
}
