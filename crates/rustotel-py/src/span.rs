// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The native `Span`: `Span` + `ReadableSpan` of `sdk/trace/__init__.py:396-585,741-1046`.
//!
//! Borrow discipline: a pyclass borrow is never held across a call into Python. Mutations go
//! through [`Span::with_core`] (a `&mut` borrow around core calls only, inside
//! [`guarded`] so diagnostics reach `logging` after the borrow is gone); getters that build
//! Python objects copy what they need out of the borrow first.

use crate::cache::cache;
use crate::context::ParentObject;
use crate::convert::enums::{kind_to_py, new_status, status_code_from_py};
use crate::convert::span_context::{span_context_from_py, span_context_to_py};
use crate::convert::value::{
    attrs_from, attrs_to_dict, lossy, opt_ns, opt_py_str, py_str, py_to_value, str_arg,
    warn_invalid_key,
};
use crate::diag::guarded;
use crate::sync::RwLockExt;
use pyo3::gc::PyVisit;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString, PyTuple};
use pyo3::PyTraverseError;
use rustotel_core::span::ExceptionInfo;
use rustotel_core::{Span as CoreSpan, SpanContext, Status, StatusCode, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

/// The processor state of one provider that the native layer keeps beside the core's: the Python
/// `SpanProcessor` objects (called after the native ones) and whether a native processor may
/// block. Shared by the provider, its tracers and their spans as a Python object, so the
/// garbage collector sees the processors through every holder and can collect cycles such as
/// processor -> exporter -> finished span -> processors.
///
/// The list is copy-on-write: span start/end iterate a snapshot without holding the lock.
#[pyclass(name = "Processors", module = "rustotel._native", frozen)]
#[derive(Default)]
pub struct Processors {
    list: RwLock<Arc<Vec<Py<PyAny>>>>,
    /// Mirrors `!list.is_empty()` so the common provider without Python processors skips the
    /// lock and the `Arc` clone on every span start and end.
    populated: AtomicBool,
    native_may_block: AtomicBool,
}

/// The Python processors at one moment, see [`Processors::snapshot`].
pub struct Snapshot(Option<Arc<Vec<Py<PyAny>>>>);

impl Snapshot {
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Py<PyAny>> {
        self.0.iter().flat_map(|list| list.iter())
    }
}

impl Processors {
    pub fn push(&self, py: Python<'_>, processor: Py<PyAny>) {
        let mut list = self.list.write_recover();
        let mut next: Vec<Py<PyAny>> = list.iter().map(|p| p.clone_ref(py)).collect();
        next.push(processor);
        *list = Arc::new(next);
        self.populated.store(true, Ordering::Release);
    }

    pub fn snapshot(&self) -> Snapshot {
        let list = self
            .populated
            .load(Ordering::Acquire)
            .then(|| self.list.read_recover().clone());
        Snapshot(list)
    }

    /// Records that a native processor registered on the provider can block in `on_end`.
    pub fn set_native_may_block(&self) {
        self.native_may_block.store(true, Ordering::Release);
    }

    /// Whether a native processor can block in `on_end`, so `Span.end` must release the GIL
    /// around it.
    pub fn native_may_block(&self) -> bool {
        self.native_may_block.load(Ordering::Acquire)
    }
}

#[pymethods]
impl Processors {
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        // a writer holds the lock only while building the next list, never across a Python call:
        // skipping a locked list under-reports references, which is safe
        if let Ok(list) = self.list.try_read() {
            for processor in list.iter() {
                visit.call(processor)?;
            }
        }
        Ok(())
    }

    /// Drops the Python processors: they are the user-supplied objects that can refer back to
    /// the provider, so this breaks the cycles through it.
    fn __clear__(&self) {
        self.populated.store(false, Ordering::Release);
        // dropped after the lock is released: a destructor may call `add_span_processor`
        let dropped = std::mem::take(&mut *self.list.write_recover());
        drop(dropped);
    }
}

/// A recording span: the SDK `Span` and `ReadableSpan` API over a core span.
#[pyclass(name = "Span", module = "rustotel._native", weakref)]
pub struct Span {
    inner: CoreSpan,
    scope: Py<PyAny>,
    resource: Py<PyAny>,
    procs: Py<Processors>,
    context_py: OnceLock<Py<PyAny>>,
    /// The parent's own `SpanContext` object, so `child.parent is parent.get_span_context()`.
    parent_py: Option<ParentObject>,
}

impl Span {
    pub fn new(
        inner: CoreSpan,
        scope: Py<PyAny>,
        resource: Py<PyAny>,
        procs: Py<Processors>,
        parent_py: Option<ParentObject>,
    ) -> Span {
        Span {
            inner,
            scope,
            resource,
            procs,
            context_py: OnceLock::new(),
            parent_py,
        }
    }

    pub fn span_context(&self) -> &SpanContext {
        self.inner.span_context()
    }

    /// `get_span_context()`: the Python `SpanContext`, built once.
    pub fn span_context_py(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let core_context = {
            let span = slf.try_borrow()?;
            if let Some(built) = span.context_py.get() {
                return Ok(built.clone_ref(py));
            }
            span.span_context().clone()
        };
        let built = span_context_to_py(py, &core_context)?.unbind();
        let span = slf.try_borrow()?;
        Ok(span.context_py.get_or_init(|| built).clone_ref(py))
    }

    /// Runs `f` on the core span under a `&mut` borrow, deferring diagnostics until the borrow
    /// is released. `f` must not call into Python.
    pub(crate) fn with_core<R>(
        slf: &Bound<'_, Self>,
        f: impl FnOnce(&mut CoreSpan) -> R,
    ) -> PyResult<R> {
        guarded(|| {
            let mut span = slf.try_borrow_mut()?;
            Ok(f(&mut span.inner))
        })
    }
}

/// `ExceptionInfo` of a Python exception instance (the `exception.*` event attributes).
pub fn exception_info(exc: &Bound<'_, PyAny>) -> PyResult<ExceptionInfo> {
    let py = exc.py();
    let mut stacktrace = String::new();
    for line in cache(py)?
        .format_exception
        .bind(py)
        .call1((exc,))?
        .try_iter()?
    {
        stacktrace.push_str(&lossy(line?.cast::<PyString>()?));
    }
    let ty = exc.get_type();
    // `__module__` can be absent or not a str on exotic classes: treat it as builtins
    let module: String = ty.getattr("__module__")?.extract().unwrap_or_default();
    let qualname: String = ty.getattr("__qualname__")?.extract()?;
    let type_name = if module.is_empty() || module == "builtins" {
        qualname
    } else {
        format!("{module}.{qualname}")
    };
    Ok(ExceptionInfo {
        type_name,
        short_type_name: ty.getattr("__name__")?.extract()?,
        message: py_str(exc)?,
        stacktrace,
    })
}

pub fn record_exception_impl(
    slf: &Bound<'_, Span>,
    exception: &Bound<'_, PyAny>,
    attributes: Option<&Bound<'_, PyAny>>,
    timestamp: Option<u64>,
    escaped: bool,
) -> PyResult<()> {
    let info = exception_info(exception)?;
    let attrs = attrs_from(attributes)?;
    Span::with_core(slf, |s| {
        s.record_exception(&info, attrs, timestamp, escaped);
    })
}

/// What `Span.__exit__` (`escaped = true`) and `use_span` (`escaped = false`) do with an
/// exception leaving the block: [`CoreSpan::handle_exception`]. The exception is only turned
/// into an [`ExceptionInfo`] when the span will use it.
pub fn handle_exception(
    slf: &Bound<'_, Span>,
    exception: &Bound<'_, PyAny>,
    escaped: bool,
) -> PyResult<()> {
    if !slf.try_borrow()?.inner.handles_exceptions() {
        return Ok(());
    }
    let info = exception_info(exception)?;
    Span::with_core(slf, |s| s.handle_exception(&info, escaped))
}

/// `Span.end`: Python processors see `_on_ending` before the native end and `on_end` after it.
///
/// The native `on_end` of the processors runs after the span's borrow is released, and with the
/// GIL released when one of them may block (a native `SimpleSpanProcessor` exporting over the
/// network), so other threads keep running and may use the span meanwhile.
pub fn end_impl(slf: &Bound<'_, Span>, end_time: Option<u64>) -> PyResult<()> {
    let py = slf.py();
    let (recording, procs, may_block) = {
        let span = slf.try_borrow()?;
        let procs = span.procs.get();
        (
            span.inner.is_recording(),
            procs.snapshot(),
            procs.native_may_block(),
        )
    };
    if recording {
        for p in procs.iter() {
            let p = p.bind(py);
            if p.hasattr("_on_ending")? {
                p.call_method1("_on_ending", (slf,))?;
            }
        }
    }
    let Some(ended) = Span::with_core(slf, |s| s.finish(end_time))? else {
        return Ok(());
    };
    if may_block {
        py.detach(|| ended.dispatch());
    } else {
        ended.dispatch();
    }
    for p in procs.iter() {
        p.bind(py).call_method1("on_end", (slf,))?;
    }
    Ok(())
}

/// `on_start` of every Python processor (`parent_context` is the `context` given to `start_span`).
pub fn notify_start(
    slf: &Bound<'_, Span>,
    procs: &Snapshot,
    context: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let py = slf.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("parent_context", context)?;
    for p in procs.iter() {
        p.bind(py).call_method("on_start", (slf,), Some(&kwargs))?;
    }
    Ok(())
}

#[pymethods]
impl Span {
    fn get_span_context(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        Span::span_context_py(slf)
    }

    #[getter]
    fn context(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        Span::span_context_py(slf)
    }

    #[getter]
    fn name(&self) -> String {
        self.inner.data().name.clone()
    }

    #[getter]
    fn kind<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        kind_to_py(py, self.inner.data().kind)
    }

    #[getter]
    fn parent<'py>(slf: &Bound<'py, Self>) -> PyResult<Option<Bound<'py, PyAny>>> {
        let py = slf.py();
        let core_parent = {
            let span = slf.try_borrow()?;
            match &span.parent_py {
                Some(parent) => {
                    let parent = parent.clone_ref(py);
                    drop(span);
                    return Ok(Some(parent.span_context(py)?.into_bound(py)));
                }
                None => span.inner.data().parent.clone(),
            }
        };
        core_parent
            .map(|parent| span_context_to_py(py, &parent))
            .transpose()
    }

    #[getter]
    fn start_time(&self) -> u64 {
        self.inner.data().start_time
    }

    #[getter]
    fn end_time(&self) -> Option<u64> {
        self.inner.data().end_time
    }

    /// A new `Status` per access.
    #[getter]
    fn status<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let Status { code, description } = slf.try_borrow()?.inner.data().status.clone();
        new_status(slf.py(), code, description.as_deref())
    }

    /// A read-only mapping of the attributes at the time of the access; array values are
    /// tuples. Unlike the stock span's live view, a mapping obtained earlier does not show
    /// later `set_attribute` calls: read the property again.
    #[getter]
    fn attributes<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let dict = attrs_to_dict(py, slf.try_borrow()?.inner.data().attributes.iter())?;
        cache(py)?.compat.bind(py).call_method1("readonly", (dict,))
    }

    #[getter]
    fn events<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyTuple>> {
        let py = slf.py();
        let raw = {
            let span = slf.try_borrow()?;
            span.inner
                .data()
                .events
                .iter()
                .map(|e| {
                    Ok((
                        e.name.clone(),
                        attrs_to_dict(py, e.attributes.iter())?,
                        e.timestamp,
                        e.attributes.dropped(),
                    ))
                })
                .collect::<PyResult<Vec<_>>>()?
        };
        let compat = cache(py)?.compat.bind(py);
        let events = raw
            .into_iter()
            .map(|(name, attributes, timestamp, dropped)| {
                compat.call_method1("make_event", (name, attributes, timestamp, dropped))
            })
            .collect::<PyResult<Vec<_>>>()?;
        PyTuple::new(py, events)
    }

    #[getter]
    fn links<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyTuple>> {
        let py = slf.py();
        let raw = {
            let span = slf.try_borrow()?;
            span.inner
                .data()
                .links
                .iter()
                .map(|l| {
                    Ok((
                        l.context.clone(),
                        attrs_to_dict(py, l.attributes.iter())?,
                        l.attributes.dropped(),
                    ))
                })
                .collect::<PyResult<Vec<_>>>()?
        };
        let compat = cache(py)?.compat.bind(py);
        let links = raw
            .into_iter()
            .map(|(context, attributes, dropped)| {
                let context = span_context_to_py(py, &context)?;
                compat.call_method1("make_link", (context, attributes, dropped))
            })
            .collect::<PyResult<Vec<_>>>()?;
        PyTuple::new(py, links)
    }

    #[getter]
    fn resource(&self, py: Python<'_>) -> Py<PyAny> {
        self.resource.clone_ref(py)
    }

    #[getter]
    fn instrumentation_scope(&self, py: Python<'_>) -> Py<PyAny> {
        self.scope.clone_ref(py)
    }

    /// Deprecated like stock: built on demand from the scope.
    #[getter]
    fn instrumentation_info<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let scope = slf.try_borrow()?.scope.clone_ref(py);
        cache(py)?
            .compat
            .bind(py)
            .call_method1("instrumentation_info", (scope,))
    }

    #[getter]
    fn dropped_attributes(&self) -> usize {
        self.inner.data().attributes.dropped()
    }

    #[getter]
    fn dropped_events(&self) -> usize {
        self.inner.data().events.dropped()
    }

    #[getter]
    fn dropped_links(&self) -> usize {
        self.inner.data().links.dropped()
    }

    pub fn is_recording(&self) -> bool {
        self.inner.is_recording()
    }

    fn set_attribute(
        slf: &Bound<'_, Self>,
        key: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let Ok(key) = key.cast::<PyString>() else {
            if slf.try_borrow()?.inner.is_recording() {
                warn_invalid_key(key)?;
            }
            return Span::with_core(slf, |s| s.set_attribute("", Value::Rejected));
        };
        let value = py_to_value(value)?;
        let key = lossy(key);
        Span::with_core(slf, |s| s.set_attribute(&key, value))
    }

    fn set_attributes(slf: &Bound<'_, Self>, attributes: &Bound<'_, PyAny>) -> PyResult<()> {
        let attrs = attrs_from(Some(attributes))?;
        Span::with_core(slf, |s| s.set_attributes(attrs))
    }

    #[pyo3(signature = (name, attributes=None, timestamp=None))]
    fn add_event(
        slf: &Bound<'_, Self>,
        name: &Bound<'_, PyAny>,
        attributes: Option<&Bound<'_, PyAny>>,
        timestamp: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let name = str_arg(name)?;
        let attrs = attrs_from(attributes)?;
        let timestamp = opt_ns(timestamp)?;
        Span::with_core(slf, |s| s.add_event(&name, attrs, timestamp))
    }

    /// Falsy contexts (the invalid `SpanContext`) are ignored like stock.
    #[pyo3(signature = (context, attributes=None))]
    fn add_link(
        slf: &Bound<'_, Self>,
        context: &Bound<'_, PyAny>,
        attributes: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        if !context.is_truthy()? {
            return Ok(());
        }
        let context = span_context_from_py(context)?;
        let attrs = attrs_from(attributes)?;
        Span::with_core(slf, |s| s.add_link(context, attrs))
    }

    fn update_name(slf: &Bound<'_, Self>, name: &Bound<'_, PyAny>) -> PyResult<()> {
        let name = str_arg(name)?;
        Span::with_core(slf, |s| s.update_name(&name))
    }

    /// Accepts a `Status` or a `StatusCode` (+ description); anything else is ignored.
    #[pyo3(signature = (status, description=None))]
    fn set_status(
        slf: &Bound<'_, Self>,
        status: &Bound<'_, PyAny>,
        description: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let py = slf.py();
        if status.is_instance(cache(py)?.status.bind(py))? {
            return Span::set_status_object(slf, status, description);
        }
        let Some(code) = status_code_from_py(status)? else {
            return Ok(());
        };
        let description = match description.filter(|d| !d.is_none()) {
            None => None,
            Some(d) => match d.cast::<PyString>() {
                Ok(s) => Some(lossy(s)),
                Err(_) => {
                    if d.is_truthy()? {
                        rustotel_core::diag::warn(
                            "opentelemetry.trace.status",
                            "Invalid status description type, expected str",
                        );
                    }
                    None
                }
            },
        };
        Span::with_core(slf, |s| s.set_status_code(code, description.as_deref()))
    }

    #[pyo3(signature = (exception, attributes=None, timestamp=None, escaped=false))]
    fn record_exception(
        slf: &Bound<'_, Self>,
        exception: &Bound<'_, PyAny>,
        attributes: Option<&Bound<'_, PyAny>>,
        timestamp: Option<&Bound<'_, PyAny>>,
        escaped: bool,
    ) -> PyResult<()> {
        record_exception_impl(slf, exception, attributes, opt_ns(timestamp)?, escaped)
    }

    #[pyo3(signature = (end_time=None))]
    fn end(slf: &Bound<'_, Self>, end_time: Option<&Bound<'_, PyAny>>) -> PyResult<()> {
        end_impl(slf, opt_ns(end_time)?)
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    #[pyo3(signature = (_exc_type=None, exc_val=None, _exc_tb=None))]
    fn __exit__(
        slf: &Bound<'_, Self>,
        _exc_type: Option<&Bound<'_, PyAny>>,
        exc_val: Option<&Bound<'_, PyAny>>,
        _exc_tb: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        if let Some(exc) = exc_val.filter(|e| !e.is_none()) {
            handle_exception(slf, exc, true)?;
        }
        end_impl(slf, None)
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.scope)?;
        visit.call(&self.resource)?;
        visit.call(&self.procs)?;
        visit.call(self.context_py.get())?;
        match &self.parent_py {
            Some(ParentObject::Span(parent)) => visit.call(parent),
            Some(ParentObject::SpanContext(ctx)) => visit.call(ctx),
            None => Ok(()),
        }
    }

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let name = slf.try_borrow()?.inner.data().name.clone();
        let context = Span::span_context_py(slf)?;
        Ok(format!(
            "Span(name=\"{name}\", context={})",
            lossy(&context.bind(slf.py()).repr()?)
        ))
    }

    #[pyo3(signature = (indent=Some(4)))]
    fn to_json(slf: &Bound<'_, Self>, indent: Option<i64>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        Ok(cache(py)?
            .compat
            .bind(py)
            .call_method1("span_to_json", (slf, indent))?
            .unbind())
    }
}

impl Span {
    /// `set_status(Status(...), description)`: the description argument is ignored (with the
    /// stock warning) in favour of the one inside the `Status`.
    fn set_status_object(
        slf: &Bound<'_, Self>,
        status: &Bound<'_, PyAny>,
        description: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let Some(code) = status_code_from_py(&status.getattr("status_code")?)? else {
            return Ok(());
        };
        let own_description = opt_py_str(&status.getattr("description")?)?;
        if let Some(ignored) = description.map_or(Ok(None), opt_py_str)? {
            let current = slf.try_borrow()?.inner.data().status.code;
            if current != StatusCode::Ok && code != StatusCode::Unset {
                rustotel_core::diag::warn(
                    "opentelemetry.sdk.trace",
                    &format!(
                        "Description {ignored} ignored. Use either `Status` or `(StatusCode, Description)`"
                    ),
                );
            }
        }
        Span::with_core(slf, |s| {
            s.set_status(Status {
                code,
                description: own_description,
            })
        })
    }
}
