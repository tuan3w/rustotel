// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! The `opentelemetry` API objects the ASGI instrumentation needs beyond [`crate::cache`],
//! resolved once, and the context operations built on them.
//!
//! Context handling goes through [`crate::context`], which reads the stock runtime's `ContextVar`
//! directly and falls back to the public `opentelemetry.context` functions when the runtime
//! context was replaced.

use crate::cache::cache;
use crate::span::Span;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyDict;

pub(super) struct Api {
    suppress_key: Py<PyAny>,
    suppress_http_key: Py<PyAny>,
    invalid_span: Py<PyAny>,
    get_global_textmap: Py<PyAny>,
    propagate: Py<PyModule>,
    composite_propagator: Py<PyAny>,
    trace_context_propagator: Py<PyAny>,
    baggage_propagator: Py<PyAny>,
    propagators: Py<PyModule>,
    re: Py<PyModule>,
    builtins: Py<PyModule>,
    coroutine_type: Py<PyAny>,
    /// An empty `Context` shared by the requests that start a trace: it is only ever read.
    empty_context: Py<PyAny>,
}

static API: PyOnceLock<Api> = PyOnceLock::new();

pub(super) fn api(py: Python<'_>) -> PyResult<&'static Api> {
    API.get_or_try_init(py, || {
        let context = py.import("opentelemetry.context")?;
        let propagate = py.import("opentelemetry.propagate")?;

        Ok(Api {
            suppress_key: context.getattr("_SUPPRESS_INSTRUMENTATION_KEY")?.unbind(),
            suppress_http_key: context
                .getattr("_SUPPRESS_HTTP_INSTRUMENTATION_KEY")?
                .unbind(),
            invalid_span: py
                .import("opentelemetry.trace")?
                .getattr("INVALID_SPAN")?
                .unbind(),
            get_global_textmap: propagate.getattr("get_global_textmap")?.unbind(),
            propagate: propagate.clone().unbind(),
            composite_propagator: py
                .import("opentelemetry.propagators.composite")?
                .getattr("CompositePropagator")?
                .unbind(),
            trace_context_propagator: py
                .import("opentelemetry.trace.propagation.tracecontext")?
                .getattr("TraceContextTextMapPropagator")?
                .unbind(),
            baggage_propagator: py
                .import("opentelemetry.baggage.propagation")?
                .getattr("W3CBaggagePropagator")?
                .unbind(),
            propagators: py
                .import("opentelemetry.instrumentation.propagators")?
                .unbind(),
            re: py.import("re")?.unbind(),
            builtins: py.import("builtins")?.unbind(),
            coroutine_type: py.import("types")?.getattr("CoroutineType")?.unbind(),
            empty_context: cache(py)?.context_cls.bind(py).call0()?.unbind(),
        })
    })
}

impl Api {
    pub(super) fn re<'py>(&self, py: Python<'py>) -> &Bound<'py, PyModule> {
        self.re.bind(py)
    }

    pub(super) fn coroutine_type<'py>(&self, py: Python<'py>) -> &Bound<'py, PyAny> {
        self.coroutine_type.bind(py)
    }

    pub(super) fn builtins<'py>(&self, py: Python<'py>) -> &Bound<'py, PyModule> {
        self.builtins.bind(py)
    }

    /// `get_global_response_propagator()`.
    pub(super) fn response_propagator<'py>(
        &self,
        py: Python<'py>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let found = self
            .propagators
            .bind(py)
            .getattr(intern!(py, "_RESPONSE_PROPAGATOR"))?;
        Ok((!found.is_none()).then_some(found))
    }

    /// Whether `textmap` is exactly `CompositePropagator([TraceContextTextMapPropagator,
    /// W3CBaggagePropagator])`, the default: with no `traceparent` and no `baggage` header it
    /// extracts nothing and returns a new empty `Context`.
    pub(super) fn is_default_textmap(
        &self,
        py: Python<'_>,
        textmap: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        if !textmap.get_type().is(self.composite_propagator.bind(py)) {
            return Ok(false);
        }
        let list = textmap.getattr(intern!(py, "_propagators"))?;
        let items: Vec<Bound<'_, PyAny>> = list.try_iter()?.collect::<PyResult<_>>()?;
        Ok(items.len() == 2
            && items[0]
                .get_type()
                .is(self.trace_context_propagator.bind(py))
            && items[1].get_type().is(self.baggage_propagator.bind(py)))
    }

    pub(super) fn global_textmap<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        // `get_global_textmap()` returns the module's `_HTTP_TEXT_FORMAT`: read it directly while
        // the function is still the one the API ships
        let module = self.propagate.bind(py);
        let function = module.getattr(intern!(py, "get_global_textmap"))?;
        if function.is(self.get_global_textmap.bind(py)) {
            module.getattr(intern!(py, "_HTTP_TEXT_FORMAT"))
        } else {
            function.call0()
        }
    }
}

/// `opentelemetry.context.get_current()`.
pub(super) fn current_context<'py>(py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
    Ok(crate::context::current_context(py)?.cast_into::<PyDict>()?)
}

/// `is_http_instrumentation_enabled()` for the context `ctx`.
pub(super) fn http_instrumentation_enabled(
    py: Python<'_>,
    ctx: &Bound<'_, PyDict>,
) -> PyResult<bool> {
    let api = api(py)?;
    for key in [
        api.suppress_key.bind(py),
        &intern!(py, "suppress_instrumentation").clone().into_any(),
        api.suppress_http_key.bind(py),
    ] {
        if let Some(value) = ctx.get_item(key)? {
            if value.is_truthy()? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Whether `trace.get_current_span(ctx)` is a real span, i.e. not `INVALID_SPAN`.
pub(super) fn has_active_span(py: Python<'_>, ctx: &Bound<'_, PyDict>) -> PyResult<bool> {
    let c = cache(py)?;
    let Some(span) = ctx.get_item(c.span_key.bind(py))? else {
        return Ok(false);
    };
    if span.is(api(py)?.invalid_span.bind(py)) {
        return Ok(false);
    }
    Ok(span.cast::<Span>().is_ok() || span.is_instance(c.trace_span_abc.bind(py))?)
}

/// `set_span_in_context(span, Context(base))`: a new `Context` holding `base` plus `span`.
pub(super) fn context_with_span<'py>(
    py: Python<'py>,
    base: Option<&Bound<'py, PyDict>>,
    span: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    crate::context::context_with_span(py, base, span)
}

/// `opentelemetry.context.attach(ctx)`: the token.
pub(super) fn attach<'py>(py: Python<'py>, ctx: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    crate::context::attach_context(py, ctx)
}

/// `opentelemetry.context.detach(token)`.
pub(super) fn detach(py: Python<'_>, token: &Bound<'_, PyAny>) -> PyResult<()> {
    crate::context::detach(py, token)
}

/// An empty `Context` for a request that starts a new trace (a context that is only read: the
/// start of a span takes its parent from it), or a new one when Python code (a sampler or a span
/// processor) gets to see it.
pub(super) fn empty_context(py: Python<'_>, fresh: bool) -> PyResult<Bound<'_, PyDict>> {
    let empty = if fresh {
        cache(py)?.context_cls.bind(py).call0()?
    } else {
        api(py)?.empty_context.bind(py).clone()
    };
    Ok(empty.cast_into::<PyDict>()?)
}
