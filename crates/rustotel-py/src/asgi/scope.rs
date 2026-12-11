// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Typed reads of an ASGI scope and of ASGI header lists.
//!
//! Only well-formed scopes are modelled. Anything else (a scope that is not a `dict`, a server
//! tuple of the wrong types, ...) is reported as [`ScopeError::Unusual`] and the request is
//! served by the stock instrumentation, which defines what happens to such input.

use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyInt, PyList, PyString, PyTuple};
use std::borrow::Cow;

pub(super) enum ScopeError {
    /// The scope has a shape the native path does not model.
    Unusual,
    Python(PyErr),
}

impl From<PyErr> for ScopeError {
    fn from(err: PyErr) -> Self {
        ScopeError::Python(err)
    }
}

pub(super) type ScopeResult<T> = Result<T, ScopeError>;

/// `scope.get(key)` as a `str`: `None` for a missing key; `Unusual` for another type.
fn text<'py>(
    scope: &Bound<'py, PyDict>,
    key: &Bound<'py, PyString>,
) -> ScopeResult<Option<Bound<'py, PyString>>> {
    match scope.get_item(key)? {
        None => Ok(None),
        Some(v) => v
            .cast_into::<PyString>()
            .map(Some)
            .map_err(|_| ScopeError::Unusual),
    }
}

/// A port: `int` or `None`.
fn port(obj: &Bound<'_, PyAny>) -> ScopeResult<Option<i64>> {
    if obj.is_none() {
        return Ok(None);
    }
    if !obj.is_exact_instance_of::<PyInt>() {
        return Err(ScopeError::Unusual);
    }
    obj.extract().map(Some).map_err(|_| ScopeError::Unusual)
}

/// `(host, port)` of the `server` or `client` entry.
fn address<'py>(
    obj: &Bound<'py, PyAny>,
) -> ScopeResult<(Option<Bound<'py, PyString>>, Option<i64>)> {
    let tuple = obj.cast::<PyTuple>().map_err(|_| ScopeError::Unusual)?;
    if tuple.len() != 2 {
        return Err(ScopeError::Unusual);
    }
    let host = tuple.get_item(0)?;
    let host = if host.is_none() {
        None
    } else {
        Some(
            host.cast_into::<PyString>()
                .map_err(|_| ScopeError::Unusual)?,
        )
    };
    Ok((host, port(&tuple.get_item(1)?)?))
}

/// The scope fields the instrumentation reads. Python objects are kept as bound handles so the
/// text they hold can be borrowed for the duration of the request set-up.
pub(super) struct Fields<'py> {
    pub scheme: Option<Bound<'py, PyString>>,
    pub http_version: Option<Bound<'py, PyString>>,
    pub path: Option<Bound<'py, PyString>>,
    pub method: Option<Bound<'py, PyString>>,
    pub query_string: Option<Bound<'py, PyBytes>>,
    pub server: Option<(Option<Bound<'py, PyString>>, Option<i64>)>,
    pub client: Option<(Option<Bound<'py, PyString>>, Option<i64>)>,
    pub headers: Option<Bound<'py, PyAny>>,
}

impl<'py> Fields<'py> {
    pub(super) fn read(scope: &Bound<'py, PyDict>) -> ScopeResult<Self> {
        let py = scope.py();
        let query_string = match scope.get_item(intern!(py, "query_string"))? {
            None => None,
            Some(q) if q.is_none() => None,
            Some(q) => Some(q.cast_into::<PyBytes>().map_err(|_| ScopeError::Unusual)?),
        };
        let server = match scope.get_item(intern!(py, "server"))? {
            Some(s) if !s.is_none() => Some(address(&s)?),
            _ => None,
        };
        let client = match scope.get_item(intern!(py, "client"))? {
            Some(c) if !c.is_none() => Some(address(&c)?),
            _ => None,
        };
        let headers = scope
            .get_item(intern!(py, "headers"))?
            .filter(|h| !h.is_none());
        Ok(Fields {
            scheme: text(scope, intern!(py, "scheme"))?,
            http_version: text(scope, intern!(py, "http_version"))?,
            path: text(scope, intern!(py, "path"))?,
            method: text(scope, intern!(py, "method"))?,
            query_string,
            server,
            client,
            headers,
        })
    }
}

/// The header values the request set-up needs, found in one pass over `scope["headers"]`.
#[derive(Default)]
pub(super) struct HeaderScan<'py> {
    /// Every `host` header value, in order.
    pub hosts: Vec<Bound<'py, PyBytes>>,
    pub user_agent: Option<Bound<'py, PyBytes>>,
    pub content_length: Option<Bound<'py, PyBytes>>,
    /// A `traceparent` or `baggage` header is present.
    pub propagation: bool,
}

/// One `(name, value)` entry of an ASGI header list (a tuple or a two-element list of bytes).
pub(super) fn header_pair<'py>(
    item: &Bound<'py, PyAny>,
) -> Option<(Bound<'py, PyBytes>, Bound<'py, PyBytes>)> {
    let (name, value) = if let Ok(t) = item.cast_exact::<PyTuple>() {
        (
            t.get_item(0).ok()?,
            t.get_item(1).ok().filter(|_| t.len() == 2)?,
        )
    } else if let Ok(l) = item.cast_exact::<PyList>() {
        (
            l.get_item(0).ok()?,
            l.get_item(1).ok().filter(|_| l.len() == 2)?,
        )
    } else {
        let mut parts = item.try_iter().ok()?;
        let name = parts.next()?.ok()?;
        let value = parts.next()?.ok()?;
        if parts.next().is_some() {
            return None;
        }
        (name, value)
    };
    Some((name.cast_into().ok()?, value.cast_into().ok()?))
}

/// Calls `f` for each header of an ASGI header list; `Unusual` when an entry is malformed.
pub(super) fn for_each_header<'py>(
    headers: &Bound<'py, PyAny>,
    mut f: impl FnMut(Bound<'py, PyBytes>, Bound<'py, PyBytes>) -> PyResult<()>,
) -> ScopeResult<()> {
    for item in headers.try_iter().map_err(|_| ScopeError::Unusual)? {
        let (name, value) = header_pair(&item?).ok_or(ScopeError::Unusual)?;
        f(name, value)?;
    }
    Ok(())
}

impl<'py> HeaderScan<'py> {
    pub(super) fn read(headers: Option<&Bound<'py, PyAny>>) -> ScopeResult<Self> {
        let mut scan = HeaderScan::default();
        let Some(headers) = headers else {
            return Ok(scan);
        };
        for_each_header(headers, |name, value| {
            let name = name.as_bytes();
            if name.eq_ignore_ascii_case(b"host") {
                scan.hosts.push(value);
            } else if name.eq_ignore_ascii_case(b"user-agent") {
                scan.user_agent.get_or_insert(value);
            } else if name.eq_ignore_ascii_case(b"content-length") {
                scan.content_length.get_or_insert(value);
            } else if name.eq_ignore_ascii_case(b"traceparent")
                || name.eq_ignore_ascii_case(b"baggage")
            {
                scan.propagation = true;
            }
            Ok(())
        })?;
        Ok(scan)
    }
}

/// `_decode_header_item`: UTF-8, else `bytes.decode("unicode_escape")` (a text with escape
/// sequences interpreted, which only Python can decode exactly).
pub(super) fn decode_header<'a>(bytes: &'a Bound<'_, PyBytes>) -> PyResult<Cow<'a, str>> {
    match std::str::from_utf8(bytes.as_bytes()) {
        Ok(text) => Ok(Cow::Borrowed(text)),
        Err(_) => bytes
            .call_method1(intern!(bytes.py(), "decode"), ("unicode_escape",))?
            .extract::<String>()
            .map(Cow::Owned),
    }
}

/// `scope.get("type")` when it is `"http"` or `"websocket"`, else `""`; `Unusual` when it is
/// missing or not a `str`.
pub(super) fn scope_type(scope: &Bound<'_, PyDict>) -> ScopeResult<&'static str> {
    let py = scope.py();
    let value = scope
        .get_item(intern!(py, "type"))?
        .ok_or(ScopeError::Unusual)?;
    let text = value.cast::<PyString>().map_err(|_| ScopeError::Unusual)?;
    Ok(match &*text.to_cow().map_err(|_| ScopeError::Unusual)? {
        "http" => "http",
        "websocket" => "websocket",
        _ => "",
    })
}
