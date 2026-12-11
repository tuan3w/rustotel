// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The native `Tracer` (`Tracer.start_span` / `start_as_current_span` of
//! `sdk/trace/__init__.py:1066-1215`) and the `start_as_current_span` context manager.

use crate::cache::cache;
use crate::context::{
    attach_span, current_context, detach, parent_span_context, parent_span_context_py, Parent,
};
use crate::convert::enums::kind_from_py;
use crate::convert::span_context::{span_context_from_py, span_context_to_py};
use crate::convert::value::{attrs_from, attrs_to_dict, opt_ns, str_arg};
use crate::errors::take_pending;
use crate::sampler::Stash;
use crate::span::{end_impl, handle_exception, notify_start, Processors, Span};
use crate::sync::{MutexExt, RwLockExt};
use pyo3::exceptions::{PyException, PyRuntimeError};
use pyo3::gc::PyVisit;
use pyo3::prelude::*;
use pyo3::types::PyTuple;
use pyo3::PyTraverseError;
use rustotel_core::{
    BoundedAttributes, Link, SpanBuilder, SpanKind, StartedSpan, Status, Tracer as CoreTracer,
    Value,
};
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};

/// The arguments of `start_span`, as Python passed them.
struct SpanRequest<'py> {
    name: Bound<'py, PyAny>,
    context: Option<Bound<'py, PyAny>>,
    kind: Option<Bound<'py, PyAny>>,
    attributes: Option<Bound<'py, PyAny>>,
    links: Option<Bound<'py, PyAny>>,
    start_time: Option<Bound<'py, PyAny>>,
    record_exception: bool,
    set_status_on_exception: bool,
}

/// A [`SpanRequest`] kept by a [`SpanScope`] until it is entered (and again by each recreated
/// scope of a decorated function).
struct StoredRequest {
    name: Py<PyAny>,
    context: Option<Py<PyAny>>,
    kind: Option<Py<PyAny>>,
    attributes: Option<Py<PyAny>>,
    links: Option<Py<PyAny>>,
    start_time: Option<Py<PyAny>>,
    record_exception: bool,
    set_status_on_exception: bool,
}

fn unbind(arg: &Option<Bound<'_, PyAny>>) -> Option<Py<PyAny>> {
    arg.as_ref().map(|a| a.clone().unbind())
}

fn bind<'py>(py: Python<'py>, arg: &Option<Py<PyAny>>) -> Option<Bound<'py, PyAny>> {
    arg.as_ref().map(|a| a.bind(py).clone())
}

fn clone_ref(py: Python<'_>, arg: &Option<Py<PyAny>>) -> Option<Py<PyAny>> {
    arg.as_ref().map(|a| a.clone_ref(py))
}

impl SpanRequest<'_> {
    fn store(&self) -> StoredRequest {
        StoredRequest {
            name: self.name.clone().unbind(),
            context: unbind(&self.context),
            kind: unbind(&self.kind),
            attributes: unbind(&self.attributes),
            links: unbind(&self.links),
            start_time: unbind(&self.start_time),
            record_exception: self.record_exception,
            set_status_on_exception: self.set_status_on_exception,
        }
    }

    /// What a Python sampler gets to see (the original objects, `None` contexts dropped).
    fn stash(&self, py: Python<'_>) -> Stash {
        Stash {
            context: self
                .context
                .as_ref()
                .filter(|c| !c.is_none())
                .map(|c| c.clone().unbind()),
            attributes: unbind(&self.attributes),
            links: match &self.links {
                Some(l) if !l.is_none() => l.clone().unbind(),
                _ => PyTuple::empty(py).into_any().unbind(),
            },
        }
    }
}

impl StoredRequest {
    fn traverse(&self, visit: &PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.name)?;
        visit.call(&self.context)?;
        visit.call(&self.kind)?;
        visit.call(&self.attributes)?;
        visit.call(&self.links)?;
        visit.call(&self.start_time)
    }

    fn bind<'py>(&self, py: Python<'py>) -> SpanRequest<'py> {
        SpanRequest {
            name: self.name.bind(py).clone(),
            context: bind(py, &self.context),
            kind: bind(py, &self.kind),
            attributes: bind(py, &self.attributes),
            links: bind(py, &self.links),
            start_time: bind(py, &self.start_time),
            record_exception: self.record_exception,
            set_status_on_exception: self.set_status_on_exception,
        }
    }

    fn clone_ref(&self, py: Python<'_>) -> StoredRequest {
        StoredRequest {
            name: self.name.clone_ref(py),
            context: clone_ref(py, &self.context),
            kind: clone_ref(py, &self.kind),
            attributes: clone_ref(py, &self.attributes),
            links: clone_ref(py, &self.links),
            start_time: clone_ref(py, &self.start_time),
            record_exception: self.record_exception,
            set_status_on_exception: self.set_status_on_exception,
        }
    }
}

/// The SDK `Tracer` over a core tracer. `enabled`/`config` follow the provider's tracer
/// configurator; Python samplers/id generators are called back from the core.
#[pyclass(name = "Tracer", module = "rustotel._native", frozen)]
pub struct Tracer {
    pub core: CoreTracer,
    pub scope: Py<PyAny>,
    pub resource: RwLock<Py<PyAny>>,
    pub procs: Py<Processors>,
    pub enabled: AtomicBool,
    pub config: RwLock<Py<PyAny>>,
    /// Whether a Python sampler may run, i.e. whether [`Stash`] must be installed per span.
    pub stash_needed: bool,
    /// The provider's `max_span_attributes`.
    pub attribute_limit: Option<usize>,
    pub sampler: Py<PyAny>,
    pub id_generator: Py<PyAny>,
}

fn links_from(links: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<Link>> {
    let Some(links) = links.filter(|l| !l.is_none()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for link in links.try_iter()? {
        let link = link?;
        if !link.is_truthy()? {
            continue;
        }
        let context = span_context_from_py(&link.getattr("context")?)?;
        let attrs = attrs_from(Some(&link.getattr("attributes")?))?;
        out.push(Link {
            context,
            attributes: BoundedAttributes::from_items(None, None, attrs).frozen(),
        });
    }
    Ok(out)
}

impl Tracer {
    /// `Tracer.start_span`. A disabled tracer returns `NonRecordingSpan(parent context)`; an
    /// exception raised by a Python sampler or id generator is re-raised after the core call.
    fn start<'py>(
        &self,
        py: Python<'py>,
        req: &SpanRequest<'py>,
        current: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let c = cache(py)?;
        let context = req.context.as_ref();
        let parent = parent_span_context(py, context, current)?;
        if !self.enabled.load(Ordering::Relaxed) {
            let parent_context = parent_span_context_py(py, context)?;
            return c.non_recording_span.bind(py).call1((parent_context,));
        }
        let mut builder = SpanBuilder::new(str_arg(&req.name)?);
        builder.parent = parent.as_ref().map(|p| &p.ctx);
        builder.kind = kind_from_py(req.kind.as_ref())?;
        builder.attributes = attrs_from(req.attributes.as_ref())?;
        builder.links = links_from(req.links.as_ref())?;
        builder.start_time = opt_ns(req.start_time.as_ref())?;
        builder.record_exception = req.record_exception;
        builder.set_status_on_exception = req.set_status_on_exception;
        let stash = self.stash_needed.then(|| req.stash(py));
        self.launch(py, builder, parent.as_ref(), context, stash)
    }

    /// Whether setting `attributes` again after `start_span` could change the span: the stock
    /// ASGI middleware sets every start attribute a second time, and with more attributes than
    /// the limit allows each of those sets evicts (and counts) another one; a Python sampler can
    /// also replace the start attributes. Without either the second pass is a no-op.
    pub(crate) fn attributes_need_reapplying(&self, count: usize) -> bool {
        self.stash_needed || self.attribute_limit.is_some_and(|limit| count > limit)
    }

    /// `start_span(name, context=context, kind=kind, attributes=attributes)` for callers that
    /// already hold native values (the ASGI instrumentation). `context` is a real `Context`.
    pub(crate) fn start_native<'py>(
        &self,
        py: Python<'py>,
        name: Cow<'_, str>,
        kind: SpanKind,
        context: &Bound<'py, PyAny>,
        attributes: Vec<(String, Value)>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let parent = parent_span_context(py, Some(context), None)?;
        if !self.enabled.load(Ordering::Relaxed) {
            let parent_context = parent_span_context_py(py, Some(context))?;
            return cache(py)?
                .non_recording_span
                .bind(py)
                .call1((parent_context,));
        }
        let stash = self.stash_needed.then(|| Stash {
            context: Some(context.clone().unbind()),
            attributes: attrs_to_dict(py, attributes.iter())
                .ok()
                .map(|d| d.into_any().unbind()),
            links: PyTuple::empty(py).into_any().unbind(),
        });
        let mut builder = SpanBuilder::new(name);
        builder.parent = parent.as_ref().map(|p| &p.ctx);
        builder.kind = kind;
        builder.attributes = attributes;
        self.launch(py, builder, parent.as_ref(), Some(context), stash)
    }

    /// Starts and ends an internal span in one step, without creating the Python span object.
    ///
    /// Only valid while nothing in Python can observe the span ([`Tracer::instant_capable`]).
    /// Returns whether the span was recorded (`span.is_recording()` of the stock span). `status`
    /// is set as if by `span.set_status(status)` before the end.
    pub(crate) fn record_instant(
        &self,
        py: Python<'_>,
        name: String,
        context: &Bound<'_, PyAny>,
        attributes: Vec<(String, Value)>,
        status: Option<Status>,
    ) -> PyResult<bool> {
        if !self.enabled.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let parent = parent_span_context(py, Some(context), None)?;
        let mut builder = SpanBuilder::new(name);
        builder.parent = parent.as_ref().map(|p| &p.ctx);
        builder.attributes = attributes;
        let started = self.core.start_span(builder);
        if let Some(err) = take_pending() {
            return Err(err);
        }
        let StartedSpan::Recording(mut span) = started else {
            return Ok(false);
        };
        if let Some(status) = status {
            span.set_status(status);
        }
        if let Some(ended) = span.finish(None) {
            if self.procs.get().native_may_block() {
                py.detach(|| ended.dispatch());
            } else {
                ended.dispatch();
            }
        }
        Ok(true)
    }

    /// Whether nothing in Python can observe a span while it exists: no Python span processor and
    /// no Python sampler or id generator.
    pub(crate) fn instant_capable(&self) -> bool {
        !self.stash_needed && self.procs.get().snapshot().is_empty()
    }

    /// Runs the core `start_span` (with the Python sampler's view of the arguments installed
    /// when one may run) and wraps the result in the Python object `start_span` returns.
    fn launch<'py>(
        &self,
        py: Python<'py>,
        builder: SpanBuilder<'_>,
        parent: Option<&Parent>,
        context: Option<&Bound<'py, PyAny>>,
        stash: Option<Stash>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let started = {
            let _stash = stash.map(Stash::install);
            self.core.start_span(builder)
        };
        if let Some(err) = take_pending() {
            return Err(err);
        }
        match started {
            StartedSpan::Recording(inner) => {
                let span = Bound::new(
                    py,
                    Span::new(
                        inner,
                        self.scope.clone_ref(py),
                        self.resource.read_recover().clone_ref(py),
                        self.procs.clone_ref(py),
                        parent
                            .filter(|p| p.ctx.is_valid())
                            .map(|p| p.py.clone_ref(py)),
                    ),
                )?;
                let procs = self.procs.get().snapshot();
                if !procs.is_empty() {
                    notify_start(&span, &procs, context)?;
                }
                Ok(span.into_any())
            }
            StartedSpan::NonRecording(ctx) => cache(py)?
                .non_recording_span
                .bind(py)
                .call1((span_context_to_py(py, &ctx)?,)),
        }
    }
}

// the `start_span`/`start_as_current_span` signatures are the OpenTelemetry API's
#[pymethods]
impl Tracer {
    #[pyo3(signature = (name, context=None, kind=None, attributes=None, links=None, start_time=None, record_exception=true, set_status_on_exception=true))]
    #[allow(clippy::too_many_arguments, reason = "mirrors the Python signature")]
    fn start_span<'py>(
        &self,
        py: Python<'py>,
        name: &Bound<'py, PyAny>,
        context: Option<&Bound<'py, PyAny>>,
        kind: Option<&Bound<'py, PyAny>>,
        attributes: Option<&Bound<'py, PyAny>>,
        links: Option<&Bound<'py, PyAny>>,
        start_time: Option<&Bound<'py, PyAny>>,
        record_exception: bool,
        set_status_on_exception: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = SpanRequest {
            name: name.clone(),
            context: context.cloned(),
            kind: kind.cloned(),
            attributes: attributes.cloned(),
            links: links.cloned(),
            start_time: start_time.cloned(),
            record_exception,
            set_status_on_exception,
        };
        self.start(py, &request, None)
    }

    #[pyo3(signature = (name, context=None, kind=None, attributes=None, links=None, start_time=None, record_exception=true, set_status_on_exception=true, end_on_exit=true))]
    #[allow(clippy::too_many_arguments, reason = "mirrors the Python signature")]
    fn start_as_current_span<'py>(
        slf: &Bound<'py, Self>,
        name: &Bound<'py, PyAny>,
        context: Option<&Bound<'py, PyAny>>,
        kind: Option<&Bound<'py, PyAny>>,
        attributes: Option<&Bound<'py, PyAny>>,
        links: Option<&Bound<'py, PyAny>>,
        start_time: Option<&Bound<'py, PyAny>>,
        record_exception: bool,
        set_status_on_exception: bool,
        end_on_exit: bool,
    ) -> SpanScope {
        let request = SpanRequest {
            name: name.clone(),
            context: context.cloned(),
            kind: kind.cloned(),
            attributes: attributes.cloned(),
            links: links.cloned(),
            start_time: start_time.cloned(),
            record_exception,
            set_status_on_exception,
        };
        SpanScope::new(slf.clone().unbind(), request.store(), end_on_exit)
    }

    fn _is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    fn _set_tracer_config(&self, config: &Bound<'_, PyAny>) -> PyResult<()> {
        let enabled = config.getattr("is_enabled")?.is_truthy()?;
        self.enabled.store(enabled, Ordering::Relaxed);
        // the replaced object is released outside the lock: that can run Python code
        let replaced =
            std::mem::replace(&mut *self.config.write_recover(), config.clone().unbind());
        drop(replaced);
        Ok(())
    }

    #[getter]
    fn _tracer_config(&self, py: Python<'_>) -> Py<PyAny> {
        self.config.read_recover().clone_ref(py)
    }

    fn _set_resource(&self, resource: Py<PyAny>) {
        let replaced = std::mem::replace(&mut *self.resource.write_recover(), resource);
        drop(replaced);
    }

    #[getter]
    fn resource(&self, py: Python<'_>) -> Py<PyAny> {
        self.resource.read_recover().clone_ref(py)
    }

    #[getter]
    fn sampler(&self, py: Python<'_>) -> Py<PyAny> {
        self.sampler.clone_ref(py)
    }

    #[getter]
    fn id_generator(&self, py: Python<'_>) -> Py<PyAny> {
        self.id_generator.clone_ref(py)
    }

    #[getter]
    fn _instrumentation_scope(&self, py: Python<'_>) -> Py<PyAny> {
        self.scope.clone_ref(py)
    }

    /// Deprecated like stock: built on demand from the scope.
    #[getter]
    fn instrumentation_info<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        cache(py)?
            .compat
            .bind(py)
            .call_method1("instrumentation_info", (self.scope.bind(py),))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.scope)?;
        visit.call(&self.procs)?;
        visit.call(&self.sampler)?;
        visit.call(&self.id_generator)?;
        // `RwLock` writers never hold the lock across Python code; a locked field is skipped
        if let Ok(resource) = self.resource.try_read() {
            visit.call(&*resource)?;
        }
        if let Ok(config) = self.config.try_read() {
            visit.call(&*config)?;
        }
        Ok(())
    }
}

enum ScopeState {
    Fresh,
    /// The started span and the context token of its `attach`.
    Active(Py<PyAny>, Py<PyAny>),
    /// Entered (successfully or not) and no longer usable.
    Spent,
}

/// `start_as_current_span`: a single-use context manager and (via `__call__`) a decorator that
/// recreates itself on every call, sync and async (`util/_decorator.py`).
///
/// The state lock is only held to swap the state, never across a call into Python.
#[pyclass(name = "SpanScope", module = "rustotel._native", frozen)]
pub struct SpanScope {
    tracer: Py<Tracer>,
    request: StoredRequest,
    end_on_exit: bool,
    state: Mutex<ScopeState>,
}

impl SpanScope {
    fn new(tracer: Py<Tracer>, request: StoredRequest, end_on_exit: bool) -> SpanScope {
        SpanScope {
            tracer,
            request,
            end_on_exit,
            state: Mutex::new(ScopeState::Fresh),
        }
    }

    fn generator_error() -> PyErr {
        PyRuntimeError::new_err("generator didn't yield")
    }

    /// Takes the entered span and token; leaves the state untouched when none is active.
    fn take_active(&self) -> Option<(Py<PyAny>, Py<PyAny>)> {
        let mut state = self.state.lock_recover();
        match std::mem::replace(&mut *state, ScopeState::Spent) {
            ScopeState::Active(span, token) => Some((span, token)),
            previous => {
                *state = previous;
                None
            }
        }
    }

    /// `use_span`'s handling of an exception leaving the block: record it and set `ERROR`, as
    /// the span's own flags (the ones of this scope's request) say. The only other span a
    /// tracer returns is a `NonRecordingSpan`, which ignores both.
    fn record_on_span(span: &Bound<'_, PyAny>, exc: &Bound<'_, PyAny>) -> PyResult<()> {
        match span.cast::<Span>() {
            Ok(native) => handle_exception(native, exc, false),
            Err(_) => Ok(()),
        }
    }
}

/// `span.end()` of a native or foreign span.
fn end_span(span: &Bound<'_, PyAny>) -> PyResult<()> {
    if let Ok(native) = span.cast::<Span>() {
        return end_impl(native, None);
    }
    span.call_method0("end")?;
    Ok(())
}

#[pymethods]
impl SpanScope {
    fn __enter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        {
            let mut state = self.state.lock_recover();
            if !matches!(
                std::mem::replace(&mut *state, ScopeState::Spent),
                ScopeState::Fresh
            ) {
                return Err(Self::generator_error());
            }
        }
        let tracer = self.tracer.get();
        // the context `start` reads its parent from is the one `attach` extends, unless Python
        // code (a sampler, a span processor) ran in between and may have attached another
        let current = current_context(py)?;
        let reuse = !tracer.stash_needed && tracer.procs.get().snapshot().is_empty();
        let span = tracer.start(py, &self.request.bind(py), reuse.then_some(&current))?;
        let token = attach_span(py, &span, reuse.then_some(current))?;
        *self.state.lock_recover() = ScopeState::Active(span.clone().unbind(), token.unbind());
        Ok(span)
    }

    /// Detach, then record/status (only `Exception`s, not other `BaseException`s, with
    /// `escaped=False`), then end: the order of `use_span`.
    #[pyo3(signature = (_exc_type=None, exc_val=None, _exc_tb=None))]
    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: Option<&Bound<'_, PyAny>>,
        exc_val: Option<&Bound<'_, PyAny>>,
        _exc_tb: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<bool> {
        let (span, token) = self.take_active().ok_or_else(Self::generator_error)?;
        let span = span.into_bound(py);
        let recorded = detach(py, token.bind(py)).and_then(|()| {
            match exc_val.filter(|e| e.is_instance_of::<PyException>()) {
                Some(exc) => Self::record_on_span(&span, exc),
                None => Ok(()),
            }
        });
        let ended = if self.end_on_exit {
            end_span(&span)
        } else {
            Ok(())
        };
        recorded.and(ended)?;
        Ok(false)
    }

    fn _recreate(&self, py: Python<'_>) -> SpanScope {
        SpanScope::new(
            self.tracer.clone_ref(py),
            self.request.clone_ref(py),
            self.end_on_exit,
        )
    }

    fn __call__<'py>(
        slf: &Bound<'py, Self>,
        func: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        cache(py)?
            .compat
            .bind(py)
            .call_method1("decorate", (slf, func))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.tracer)?;
        self.request.traverse(&visit)?;
        // the lock is never held across Python code: a locked state is skipped (see Processors)
        if let Ok(state) = self.state.try_lock() {
            if let ScopeState::Active(span, token) = &*state {
                visit.call(span)?;
                visit.call(token)?;
            }
        }
        Ok(())
    }
}
