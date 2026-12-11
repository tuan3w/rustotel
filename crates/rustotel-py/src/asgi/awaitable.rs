// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! The awaitables the `receive` and `send` wrappers return.
//!
//! They implement the coroutine protocol (`send`, `throw`, `close`) over the application's own
//! awaitable, so wrapping costs no Python frame. A [`Receive`](Kind::Receive) one runs the whole
//! `receive` event span around the await, like the stock `otel_receive` coroutine: the span
//! starts when the awaitable is first resumed, is current while it waits, and ends with it. An
//! [`AfterSend`](Kind::AfterSend) one ends the server span once the final response message was
//! sent.

use super::api::{api, attach, context_with_span, current_context, detach};
use super::hooks::call_hook;
use super::request::Request;
use super::status::{recording, set_status_code};
use crate::span::{end_impl, handle_exception, Span};
use crate::sync::MutexExt;
use pyo3::exceptions::{PyAttributeError, PyException, PyStopIteration};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString, PyTuple};
use rustotel_core::{SpanKind, Value};
use rustotel_http::{ends_server_span, MessageKind};
use std::borrow::Cow;
use std::sync::atomic::Ordering;

enum Kind {
    Receive,
    AfterSend {
        message: Py<PyAny>,
        inner: Py<PyAny>,
    },
}

/// A receive event span while the application waits for the event.
struct EventSpan {
    span: Py<PyAny>,
    token: Py<PyAny>,
}

enum Phase {
    NotStarted,
    Running {
        iter: Py<PyAny>,
        event: Option<EventSpan>,
    },
    Done,
}

#[pyclass(name = "AsgiAwaitable", module = "rustotel._native", frozen)]
pub struct Traced {
    request: Py<Request>,
    kind: Kind,
    phase: std::sync::Mutex<Phase>,
}

/// How the wrapped awaitable is resumed.
enum Resume<'a, 'py> {
    Send(&'a Bound<'py, PyAny>),
    Throw(&'a Bound<'py, PyTuple>),
}

impl Traced {
    pub(super) fn receive(request: Py<Request>) -> Self {
        Traced {
            request,
            kind: Kind::Receive,
            phase: std::sync::Mutex::new(Phase::NotStarted),
        }
    }

    pub(super) fn after_send(request: Py<Request>, message: Py<PyAny>, inner: Py<PyAny>) -> Self {
        Traced {
            request,
            kind: Kind::AfterSend { message, inner },
            phase: std::sync::Mutex::new(Phase::NotStarted),
        }
    }

    fn resume<'py>(&self, py: Python<'py>, how: Resume<'_, 'py>) -> PyResult<Bound<'py, PyAny>> {
        let started = {
            let mut phase = self.phase.lock_recover();
            match &*phase {
                Phase::Done => return Err(PyStopIteration::new_err(py.None())),
                Phase::Running { iter, .. } => Some(iter.clone_ref(py)),
                Phase::NotStarted => {
                    *phase = Phase::Done;
                    None
                }
            }
        };
        let iter = match started {
            Some(iter) => iter.into_bound(py),
            None => self.start(py)?,
        };
        let advanced = advance(&iter, &how);
        match advanced {
            Ok(yielded) => Ok(yielded),
            Err(err) if err.is_instance_of::<PyStopIteration>(py) => {
                let value = err.value(py).getattr(intern!(py, "value"))?;
                self.complete(py, &value)?;
                Err(PyStopIteration::new_err((value.unbind(),)))
            }
            Err(err) => {
                self.fail(py, &err);
                Err(err)
            }
        }
    }

    /// First resume: the receive event span starts and the application's awaitable is created.
    fn start<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let request = self.request.get();
        let (awaitable, event) = match &self.kind {
            Kind::Receive => {
                let settings = request.settings(py);
                let ctx = current_context(py)?;
                let span = settings.tracer.bind(py).get().start_native(
                    py,
                    Cow::Owned(request.event_span_name("receive")),
                    SpanKind::Internal,
                    ctx.as_any(),
                    Vec::new(),
                )?;
                let token = attach(py, &context_with_span(py, Some(&ctx), &span)?)?;
                let event = EventSpan {
                    span: span.unbind(),
                    token: token.unbind(),
                };
                match request.receive.bind(py).call0() {
                    Ok(awaitable) => (awaitable, Some(event)),
                    Err(err) => {
                        self.exit_event(py, Some(event), Some(&err));
                        return Err(err);
                    }
                }
            }
            Kind::AfterSend { inner, .. } => (inner.bind(py).clone(), None),
        };
        // a coroutine is its own iterator: `await` drives it directly, without the wrapper that
        // `__await__()` creates
        let iter = if awaitable.get_type().is(api(py)?.coroutine_type(py)) {
            Ok(awaitable)
        } else {
            awaitable.call_method0(intern!(py, "__await__"))
        };
        let iter = match iter {
            Ok(iter) => iter,
            Err(err) => {
                self.exit_event(py, event, Some(&err));
                return Err(err);
            }
        };
        *self.phase.lock_recover() = Phase::Running {
            iter: iter.clone().unbind(),
            event,
        };
        Ok(iter)
    }

    /// The awaited call returned `value`.
    fn complete(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let event = self.take_event();
        match &self.kind {
            Kind::Receive => {
                let outcome = self.receive_event(py, event.as_ref(), value);
                match &outcome {
                    Ok(()) => self.exit_event(py, event, None),
                    Err(err) => self.exit_event(py, event, Some(err)),
                }
                outcome
            }
            Kind::AfterSend { message, .. } => {
                end_server_span_after(py, self.request.get(), message.bind(py))
            }
        }
    }

    /// The awaited call raised `err`.
    fn fail(&self, py: Python<'_>, err: &PyErr) {
        let event = self.take_event();
        self.exit_event(py, event, Some(err));
    }

    fn take_event(&self) -> Option<EventSpan> {
        let taken = {
            let mut phase = self.phase.lock_recover();
            std::mem::replace(&mut *phase, Phase::Done)
        };
        // dropped outside the lock: releasing a Python object can run arbitrary Python code
        match taken {
            Phase::Running { event, .. } => event,
            Phase::NotStarted => {
                *self.phase.lock_recover() = Phase::NotStarted;
                None
            }
            Phase::Done => None,
        }
    }

    /// The body of the stock `with start_as_current_span(...)` after `await receive()`.
    fn receive_event(
        &self,
        py: Python<'_>,
        event: Option<&EventSpan>,
        message: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let Some(event) = event else {
            return Ok(());
        };
        let request = self.request.get();
        let settings = request.settings(py);
        let span = event.span.bind(py);
        if let Some(hook) = &settings.client_request_hook {
            call_hook(py, hook, span, &[request.scope.bind(py), message])?;
        }
        let Some(native) = recording(span) else {
            return Ok(());
        };
        let kind = message.get_item(intern!(py, "type"))?;
        let text = kind
            .cast_exact::<PyString>()
            .ok()
            .and_then(|text| text.to_cow().ok());
        let (websocket, text) = match text {
            Some(text) => (text == "websocket.receive", text.into_owned()),
            None => (kind.eq("websocket.receive")?, kind.to_string()),
        };
        if websocket {
            set_status_code(
                py,
                span,
                &200_i64.into_pyobject(py)?.into_any(),
                None,
                settings.mode,
            )?;
        }
        Span::with_core(&native, |s| {
            s.set_attribute("asgi.event.type", Value::String(text))
        })
    }

    /// Leaves the receive event span: `use_span` records the exception, detaches, ends.
    fn exit_event(&self, py: Python<'_>, event: Option<EventSpan>, err: Option<&PyErr>) {
        let Some(event) = event else {
            return;
        };
        let span = event.span.bind(py);
        let recorded = match (recording(span), err) {
            (Some(native), Some(err)) if err.is_instance_of::<PyException>(py) => {
                handle_exception(&native, err.value(py).as_any(), false)
            }
            _ => Ok(()),
        };
        let detached = detach(py, event.token.bind(py));
        let ended = match span.cast::<Span>() {
            Ok(native) if native.borrow().is_recording() => end_impl(native, None),
            _ => Ok(()),
        };
        for outcome in [recorded, detached, ended] {
            if let Err(err) = outcome {
                err.write_unraisable(py, Some(span));
            }
        }
    }
}

/// `server_span.end()` when the message just sent was the last one of the response.
fn end_server_span_after(
    py: Python<'_>,
    request: &Request,
    message: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let kind = message.get_item(intern!(py, "type"))?;
    let kind = MessageKind::from_type(&kind.extract::<Cow<'_, str>>()?);
    let flag = |name: &Bound<'_, PyString>| -> PyResult<bool> {
        match message.cast_exact::<PyDict>() {
            Ok(dict) => dict
                .get_item(name)?
                .map_or(Ok(false), |value| value.is_truthy()),
            Err(_) => message
                .call_method1(intern!(py, "get"), (name, false))?
                .is_truthy(),
        }
    };
    let ends = ends_server_span(
        kind,
        flag(intern!(py, "more_body"))?,
        flag(intern!(py, "more_trailers"))?,
        request.expecting_trailers.load(Ordering::Acquire),
    );
    if ends {
        if let Ok(native) = request.span.bind(py).cast::<Span>() {
            end_impl(native, None)?;
        }
    }
    Ok(())
}

/// `iter.send(value)` / `iter.throw(*args)`; an iterator without these methods is advanced
/// with `__next__`, and a throw into it raises the exception.
fn advance<'py>(iter: &Bound<'py, PyAny>, how: &Resume<'_, 'py>) -> PyResult<Bound<'py, PyAny>> {
    let py = iter.py();
    match how {
        Resume::Send(value) => match iter.getattr(intern!(py, "send")) {
            Ok(send) => send.call1((value,)),
            Err(err) if err.is_instance_of::<PyAttributeError>(py) && value.is_none() => {
                iter.call_method0(intern!(py, "__next__"))
            }
            Err(err) => Err(err),
        },
        Resume::Throw(args) => match iter.getattr(intern!(py, "throw")) {
            Ok(throw) => throw.call1(*args),
            Err(err) if err.is_instance_of::<PyAttributeError>(py) => {
                Err(PyErr::from_value(args.get_item(0)?))
            }
            Err(err) => Err(err),
        },
    }
}

#[pymethods]
impl Traced {
    fn __await__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.resume(py, Resume::Send(py.None().bind(py)))
    }

    fn send<'py>(&self, value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        self.resume(value.py(), Resume::Send(value))
    }

    #[pyo3(signature = (*args))]
    fn throw<'py>(&self, args: &Bound<'py, PyTuple>) -> PyResult<Bound<'py, PyAny>> {
        self.resume(args.py(), Resume::Throw(args))
    }

    /// `coroutine.close()`: closes the wrapped awaitable and leaves the event span.
    fn close(&self, py: Python<'_>) -> PyResult<()> {
        let running = {
            let mut phase = self.phase.lock_recover();
            std::mem::replace(&mut *phase, Phase::Done)
        };
        if let Phase::Running { iter, event } = running {
            let closed = iter.bind(py).call_method0(intern!(py, "close")).map(drop);
            self.exit_event(py, event, None);
            return closed;
        }
        Ok(())
    }
}
