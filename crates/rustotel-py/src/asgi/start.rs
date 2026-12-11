// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! The beginning of a request: `OpenTelemetryMiddleware.__call__` up to the call of the
//! application.

use super::api::{
    api, attach, context_with_span, current_context, detach, empty_context, has_active_span,
    http_instrumentation_enabled,
};
use super::capture::Direction;
use super::capture_all_methods;
use super::config::{AsgiCore, Settings};
use super::details::merge;
use super::hooks::call_hook;
use super::request::{Request, Tokens};
use super::scope::{decode_header, scope_type, Fields, HeaderScan, ScopeError, ScopeResult};
use super::status::recording;
use crate::span::Span;
use crate::sync::MutexExt;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};
use rustotel_core::{SpanKind, Value};
use rustotel_http::{
    collect_request_attributes, host_port_url, AttrValue, ClientAddr, RequestView, ServerAddr,
    StabilityMode,
};
use std::borrow::Cow;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use std::time::Instant;

pub(super) enum Begin {
    /// Not instrumented: call the application directly.
    PassThrough,
    /// A scope the native path does not model: the stock middleware serves it.
    Stock,
    Serve(Py<Request>),
}

pub(super) fn begin<'py>(
    core: &Bound<'py, AsgiCore>,
    scope: &Bound<'py, PyAny>,
    receive: &Bound<'py, PyAny>,
    send: &Bound<'py, PyAny>,
) -> PyResult<Begin> {
    match try_begin(core, scope, receive, send) {
        Ok(begin) => Ok(begin),
        Err(ScopeError::Unusual) => Ok(Begin::Stock),
        Err(ScopeError::Python(err)) => Err(err),
    }
}

fn lossy<'a>(text: &'a Option<Bound<'_, PyString>>) -> Option<Cow<'a, str>> {
    text.as_ref().map(|t| t.to_string_lossy())
}

/// Runs `f` with the [`RequestView`] of a scope's fields.
pub(super) fn with_view<R>(
    fields: &Fields<'_>,
    scan: &HeaderScan<'_>,
    f: impl FnOnce(&RequestView<'_>) -> ScopeResult<R>,
) -> ScopeResult<R> {
    let scheme = lossy(&fields.scheme);
    let http_version = lossy(&fields.http_version);
    let path = lossy(&fields.path);
    let method = lossy(&fields.method);
    let query = fields
        .query_string
        .as_ref()
        .map(|q| std::str::from_utf8(q.as_bytes()))
        .transpose()
        .map_err(|_| ScopeError::Unusual)?;
    let server_host = match &fields.server {
        Some((Some(host), _)) => Some(host.to_string_lossy()),
        Some((None, _)) => return Err(ScopeError::Unusual),
        None => None,
    };
    let client_host = fields.client.as_ref().and_then(|(host, _)| lossy(host));
    let hosts = scan
        .hosts
        .iter()
        .map(decode_header)
        .collect::<PyResult<Vec<_>>>()?;
    let host_refs: Vec<&str> = hosts.iter().map(|h| &**h).collect();
    let user_agent = scan.user_agent.as_ref().map(decode_header).transpose()?;
    f(&RequestView {
        scheme: scheme.as_deref(),
        server: server_host.as_deref().map(|host| ServerAddr {
            host,
            port: fields.server.as_ref().and_then(|(_, port)| *port),
        }),
        http_version: http_version.as_deref(),
        path: path.as_deref(),
        query_string: query,
        method: method.as_deref(),
        hosts: &host_refs,
        user_agent: user_agent.as_deref(),
        client: fields.client.as_ref().map(|(_, port)| ClientAddr {
            host: client_host.as_deref(),
            port: *port,
        }),
    })
}

/// The attribute value of the semantic-convention derivation, for a value that is not needed afterwards: owned text is moved, not copied.
fn owned_value(value: AttrValue<'_>) -> Value {
    match value {
        AttrValue::Str(text) => Value::String(text.into_owned()),
        AttrValue::Int(number) => Value::Int(number),
    }
}

/// `collect_request_attributes(scope, mode)` as a list of span attributes.
pub(super) fn attribute_list(
    py: Python<'_>,
    view: &RequestView<'_>,
    mode: StabilityMode,
    capture_all_methods: bool,
) -> PyResult<Vec<(String, Value)>> {
    let collected =
        collect_request_attributes(view, mode, capture_all_methods, |url| redact_url(py, url))?;
    Ok(collected
        .into_vec()
        .into_iter()
        .map(|(key, value)| (key.to_owned(), owned_value(value)))
        .collect())
}

fn try_begin<'py>(
    core: &Bound<'py, AsgiCore>,
    scope: &Bound<'py, PyAny>,
    receive: &Bound<'py, PyAny>,
    send: &Bound<'py, PyAny>,
) -> ScopeResult<Begin> {
    let py = core.py();
    let settings = core.get().settings();
    let start = Instant::now();
    // exactly a `dict`: a subclass may override the lookups the stock code goes through
    let Ok(scope_dict) = scope.cast_exact::<PyDict>() else {
        return Ok(Begin::Stock);
    };
    let ctx = current_context(py)?;
    if !http_instrumentation_enabled(py, &ctx)? {
        return Ok(Begin::PassThrough);
    }
    let scope_type = match scope_type(scope_dict)? {
        "" => return Ok(Begin::PassThrough),
        kind => kind,
    };
    let fields = Fields::read(scope_dict)?;
    let scan = HeaderScan::read(fields.headers.as_ref())?;

    let prepared = with_view(&fields, &scan, |view| {
        if !settings.excluded.is_nothing()
            && settings
                .excluded
                .url_disabled(py, &host_port_url(view).url)?
        {
            return Ok(None);
        }
        let capture_all = capture_all_methods();
        let resolved =
            settings
                .details
                .resolve(py, scope_dict, view.path, view.method, capture_all)?;
        let attributes = attribute_list(py, view, settings.mode, capture_all)?;
        Ok(Some((resolved, attributes)))
    })?;
    let Some((resolved, mut attributes)) = prepared else {
        return Ok(Begin::PassThrough);
    };
    merge(&mut attributes, resolved.extra);
    let live = settings.metrics.prepare(py, &attributes)?;

    let tracer = settings.tracer.bind(py).get();
    let Root { base, kind, outer } = trace_root(py, settings, scope_dict, ctx, scan.propagation)?;
    let parent_context = match &base {
        Some(base) => base.clone(),
        None => empty_context(py, !tracer.instant_capable())?,
    };
    let again = tracer
        .attributes_need_reapplying(attributes.len())
        .then(|| attributes.clone());
    let started = tracer.start_native(
        py,
        Cow::Borrowed(&resolved.name),
        kind,
        parent_context.as_any(),
        attributes,
    );
    let span = match started.and_then(|span| {
        // counted before the span becomes current: the measurement must not carry its exemplar
        if let (Some(live), "http") = (&live, scope_type) {
            settings.metrics.activate(py, live)?;
        }
        if let (Some(again), Some(native)) = (again, recording(&span)) {
            Span::with_core(&native, |s| s.set_attributes(again))?;
        }
        let ctx = context_with_span(py, base.as_ref(), &span)?;
        Ok((attach(py, &ctx)?.unbind(), span))
    }) {
        Ok(pair) => pair,
        Err(err) => {
            if let Some(token) = &outer {
                detach(py, token.bind(py))?;
            }
            return Err(err.into());
        }
    };
    let (inner, span) = span;
    let request = Bound::new(
        py,
        Request {
            core: core.clone().unbind(),
            scope: scope.clone().unbind(),
            receive: receive.clone().unbind(),
            send: send.clone().unbind(),
            span: span.clone().unbind(),
            name: resolved.name,
            scope_type,
            is_server: kind == SpanKind::Server,
            live,
            start,
            tokens: Mutex::new(Tokens {
                outer,
                inner: Some(inner),
            }),
            expecting_trailers: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        },
    )?;
    match serve(py, settings, &request, &span, &fields) {
        Ok(()) => Ok(Begin::Serve(request.unbind())),
        Err(err) => {
            let outcome = request.get().record_exception(py, err.value(py).as_any());
            let finished = request.get().finish(py);
            outcome.and(finished)?;
            Err(err.into())
        }
    }
}

/// Where a request's span starts: the context it is a child of (`None`: the empty one), its kind
/// and the token of the context that was attached to get there.
struct Root<'py> {
    base: Option<Bound<'py, PyDict>>,
    kind: SpanKind,
    outer: Option<Py<PyAny>>,
}

/// The [`Root`] of a request.
///
/// Under an active span the span is an internal one in the current context. Otherwise the
/// context is extracted from the request: when nothing is extracted (`None`) the empty context
/// is only read, so the span's context is built without it and no token is needed.
fn trace_root<'py>(
    py: Python<'py>,
    settings: &Settings,
    scope: &Bound<'py, PyDict>,
    ctx: Bound<'py, PyDict>,
    has_propagation_headers: bool,
) -> ScopeResult<Root<'py>> {
    if has_active_span(py, &ctx)? {
        return Ok(Root {
            base: Some(ctx),
            kind: SpanKind::Internal,
            outer: None,
        });
    }
    let Some(extracted) = extract(py, settings, scope, has_propagation_headers)? else {
        return Ok(Root {
            base: None,
            kind: SpanKind::Server,
            outer: None,
        });
    };
    let token = attach(py, &extracted)?.unbind();
    Ok(Root {
        base: Some(extracted.cast_into::<PyDict>().map_err(PyErr::from)?),
        kind: SpanKind::Server,
        outer: Some(token),
    })
}

/// The steps of the stock `try` block before the application is called.
fn serve(
    py: Python<'_>,
    settings: &Settings,
    request: &Bound<'_, Request>,
    span: &Bound<'_, PyAny>,
    fields: &Fields<'_>,
) -> PyResult<()> {
    let state = request.get();
    if state.is_server && settings.capture.captures(Direction::Request) {
        if let Some(native) = recording(span) {
            let headers = settings
                .capture
                .attributes(py, Direction::Request, fields.headers.as_ref())
                .map_err(|e| match e {
                    ScopeError::Python(err) => err,
                    ScopeError::Unusual => pyo3::exceptions::PyTypeError::new_err(
                        "ASGI headers must be a list of (name, value) pairs of bytes",
                    ),
                })?;
            if !headers.is_empty() {
                Span::with_core(&native, |s| s.set_attributes(headers))?;
            }
        }
    }
    if let Some(hook) = &settings.server_request_hook {
        call_hook(py, hook, span, &[state.scope.bind(py)])?;
    }
    Ok(())
}

/// `extract(scope, getter=asgi_getter)` with the global propagator. The default
/// `tracecontext,baggage` propagator extracts nothing from a request without `traceparent` and
/// `baggage` headers and returns an empty `Context`: that is `None` here.
fn extract<'py>(
    py: Python<'py>,
    settings: &Settings,
    scope: &Bound<'py, PyDict>,
    has_propagation_headers: bool,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let api = api(py)?;
    let textmap = api.global_textmap(py)?;
    if !has_propagation_headers && is_default_textmap(py, settings, &textmap)? {
        return Ok(None);
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item(intern!(py, "getter"), settings.getter.bind(py))?;
    textmap
        .call_method(intern!(py, "extract"), (scope, py.None()), Some(&kwargs))
        .map(Some)
}

fn is_default_textmap(
    py: Python<'_>,
    settings: &Settings,
    textmap: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    // no lock across the Python calls below: Python may switch threads, and a thread that then
    // waits for the lock would hold the GIL the owner needs to continue
    let remembered = settings
        .default_textmap
        .lock_recover()
        .as_ref()
        .map(|known| known.clone_ref(py));
    if remembered.is_some_and(|known| known.bind(py).is(textmap)) {
        return Ok(true);
    }
    let default = api(py)?.is_default_textmap(py, textmap)?;
    if default {
        let replaced = settings
            .default_textmap
            .lock_recover()
            .replace(textmap.clone().unbind());
        drop(replaced);
    }
    Ok(default)
}

/// The stock `redact_url` for the URLs the native check cannot clear.
fn redact_url(py: Python<'_>, url: &str) -> PyResult<String> {
    py.import("opentelemetry.util.http")?
        .getattr("redact_url")?
        .call1((url,))?
        .extract()
}
