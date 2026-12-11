// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Access to `opentelemetry.context` from Rust.
//!
//! `parent_span_context` is `trace.get_current_span(context).get_span_context()` with a fast
//! path: the `Context` is a `dict`, so `_SPAN_KEY` is read with `PyDict::get_item`, and a native
//! `Span` hands over its Rust `SpanContext` without any Python call.

use crate::cache::{cache, Cache, Runtime};
use crate::convert::span_context::span_context_from_py;
use crate::span::Span;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyMapping};
use rustotel_core::SpanContext;

/// The stock runtime context, while `_RUNTIME_CONTEXT` is still the object it was resolved from.
fn runtime<'a>(py: Python<'_>, c: &'a Cache) -> Option<&'a Runtime> {
    let r = c.runtime.as_ref()?;
    let current = r.namespace.bind(py).get_item(r.key.bind(py)).ok()??;
    current.is(r.object.bind(py)).then_some(r)
}

/// `opentelemetry.context.get_current()`.
pub fn current_context<'py>(py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
    let c = cache(py)?;
    let getter = runtime(py, c).map_or(&c.get_current, |r| &r.get);
    getter.bind(py).call0()
}

/// The span stored in `context` (`current`, or the current context when that is `None` too), if
/// any.
fn span_in_context<'py>(
    py: Python<'py>,
    context: Option<&Bound<'py, PyAny>>,
    current: Option<&Bound<'py, PyAny>>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let c = cache(py)?;
    let fetched;
    let ctx = if let Some(ctx) = context.filter(|ctx| !ctx.is_none()) {
        ctx
    } else if let Some(current) = current {
        current
    } else {
        fetched = current_context(py)?;
        &fetched
    };
    let found = match ctx.cast::<PyDict>() {
        Ok(dict) => dict.get_item(c.span_key.bind(py))?,
        Err(_) => {
            let v = ctx.call_method1("get", (c.span_key.bind(py),))?;
            (!v.is_none()).then_some(v)
        }
    };
    Ok(found)
}

/// Where a child's `parent` attribute comes from, so that `child.parent is
/// parent.get_span_context()` holds. A native parent is kept as the span itself: its Python
/// `SpanContext` is only built when somebody asks for it.
pub enum ParentObject {
    Span(Py<Span>),
    SpanContext(Py<PyAny>),
}

impl ParentObject {
    pub fn clone_ref(&self, py: Python<'_>) -> Self {
        match self {
            ParentObject::Span(span) => ParentObject::Span(span.clone_ref(py)),
            ParentObject::SpanContext(ctx) => ParentObject::SpanContext(ctx.clone_ref(py)),
        }
    }

    /// The Python `SpanContext` of the parent.
    pub fn span_context(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self {
            ParentObject::Span(span) => Span::span_context_py(span.bind(py)),
            ParentObject::SpanContext(ctx) => Ok(ctx.clone_ref(py)),
        }
    }
}

/// The parent as the stock tracer computes it: the Rust context plus the Python object it came
/// from.
pub struct Parent {
    pub ctx: SpanContext,
    pub py: ParentObject,
}

/// The parent `SpanContext` as the stock tracer computes it: `None` when there is no (valid)
/// span; `TypeError` when `get_span_context()` of a foreign span is not a `SpanContext`.
/// `current` is the current context when the caller already fetched it (it is only used when
/// `context` is `None`).
pub fn parent_span_context<'py>(
    py: Python<'py>,
    context: Option<&Bound<'py, PyAny>>,
    current: Option<&Bound<'py, PyAny>>,
) -> PyResult<Option<Parent>> {
    let Some(span) = span_in_context(py, context, current)? else {
        return Ok(None);
    };
    if let Ok(native) = span.cast::<Span>() {
        return Ok(Some(Parent {
            ctx: native.try_borrow()?.span_context().clone(),
            py: ParentObject::Span(native.clone().unbind()),
        }));
    }
    let c = cache(py)?;
    if !span.is_instance(c.trace_span_abc.bind(py))? {
        return Ok(None);
    }
    let sc = span.call_method0("get_span_context")?;
    if sc.is_none() {
        return Ok(None);
    }
    if !sc.is_instance(c.span_context.bind(py))? {
        return Err(PyTypeError::new_err(
            "parent_span_context must be a SpanContext or None.",
        ));
    }
    Ok(Some(Parent {
        ctx: span_context_from_py(&sc)?,
        py: ParentObject::SpanContext(sc.unbind()),
    }))
}

/// `trace.get_current_span(context).get_span_context()` (slow path for a disabled tracer).
pub fn parent_span_context_py<'py>(
    py: Python<'py>,
    context: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    py.import("opentelemetry.trace")?
        .getattr("get_current_span")?
        .call1((context,))?
        .call_method0("get_span_context")
}

/// `attach(set_span_in_context(span))`: returns the token. `current` is the current context when
/// the caller holds it already.
pub fn attach_span<'py>(
    py: Python<'py>,
    span: &Bound<'py, PyAny>,
    current: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let c = cache(py)?;
    let current = if let Some(current) = current {
        current
    } else {
        current_context(py)?
    };
    let direct = runtime(py, c);
    let new_ctx = if let (Some(_), Ok(base)) = (direct, current.cast::<PyDict>()) {
        context_with_span(py, Some(base), span)?
    } else {
        stock_context_with_span(py, &current, span)?
    };
    let setter = direct.map_or(&c.attach, |r| &r.set);
    setter.bind(py).call1((new_ctx,))
}

/// `set_span_in_context(span, current)` for a runtime context that is not the stock one: the
/// `Context` is built the way the API does it.
fn stock_context_with_span<'py>(
    py: Python<'py>,
    current: &Bound<'py, PyAny>,
    span: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let c = cache(py)?;
    let dict = if let Ok(d) = current.cast::<PyDict>() {
        d.copy()?
    } else {
        let d = PyDict::new(py);
        d.update(current.cast::<PyMapping>()?)?;
        d
    };
    dict.set_item(c.span_key.bind(py), span)?;
    c.context_cls.bind(py).call1((dict,))
}

/// `set_span_in_context(span, Context(base))`: a new `Context` holding `base` plus `span`.
///
/// The entries are written below `Context`'s immutable `__setitem__`/`update` (`PyDict_Update`,
/// `PyDict_SetItem`): the object has not escaped yet. An empty `Context` filled from the dict
/// avoids the `keys` lookup `Context(base)` makes for a `dict` subclass argument.
pub fn context_with_span<'py>(
    py: Python<'py>,
    base: Option<&Bound<'py, PyDict>>,
    span: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let c = cache(py)?;
    let ctx = c.context_cls.bind(py).call0()?.cast_into::<PyDict>()?;
    if let Some(base) = base {
        ctx.update(base.as_mapping())?;
    }
    ctx.set_item(c.span_key.bind(py), span)?;
    Ok(ctx.into_any())
}

/// `opentelemetry.context.attach(ctx)`: the token.
pub fn attach_context<'py>(
    py: Python<'py>,
    ctx: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let c = cache(py)?;
    let setter = runtime(py, c).map_or(&c.attach, |r| &r.set);
    setter.bind(py).call1((ctx,))
}

/// `opentelemetry.context.detach(token)`.
pub fn detach(py: Python<'_>, token: &Bound<'_, PyAny>) -> PyResult<()> {
    let c = cache(py)?;
    if let Some(r) = runtime(py, c) {
        if r.reset.bind(py).call1((token,)).is_ok() {
            return Ok(());
        }
    }
    // the API function reports a failed reset the way the stock instrumentation does
    c.detach.bind(py).call1((token,))?;
    Ok(())
}
