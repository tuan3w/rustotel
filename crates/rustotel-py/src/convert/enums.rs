// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `SpanKind`, `StatusCode` and `Status` <-> their Python enum members (looked up once in
//! [`crate::cache`], so identity comparisons work).

use crate::cache::cache;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use rustotel_core::{SpanKind, StatusCode};

/// In the order of the Python `SpanKind` values.
const SPAN_KINDS: [SpanKind; 5] = [
    SpanKind::Internal,
    SpanKind::Server,
    SpanKind::Client,
    SpanKind::Producer,
    SpanKind::Consumer,
];

/// In the order of the Python `StatusCode` values.
const STATUS_CODES: [StatusCode; 3] = [StatusCode::Unset, StatusCode::Ok, StatusCode::Error];

/// `kind` argument of `start_span`: `None` is `INTERNAL`; anything that is not a `SpanKind`
/// member is accepted through its `.value`, which must be a valid kind.
pub fn kind_from_py(obj: Option<&Bound<'_, PyAny>>) -> PyResult<SpanKind> {
    let Some(obj) = obj.filter(|o| !o.is_none()) else {
        return Ok(SpanKind::Internal);
    };
    let members = &cache(obj.py())?.span_kinds;
    if let Some((_, kind)) = members.iter().zip(SPAN_KINDS).find(|(m, _)| obj.is(*m)) {
        return Ok(kind);
    }
    let value: i64 = obj.getattr("value")?.extract()?;
    usize::try_from(value)
        .ok()
        .and_then(|i| SPAN_KINDS.get(i))
        .copied()
        .ok_or_else(|| PyValueError::new_err(format!("invalid SpanKind {value}")))
}

pub fn kind_to_py<'py>(py: Python<'py>, kind: SpanKind) -> PyResult<Bound<'py, PyAny>> {
    let k = &cache(py)?.span_kinds;
    let member = match kind {
        SpanKind::Internal => &k[0],
        SpanKind::Server => &k[1],
        SpanKind::Client => &k[2],
        SpanKind::Producer => &k[3],
        SpanKind::Consumer => &k[4],
    };
    Ok(member.bind(py).clone())
}

/// The core status code of a `StatusCode` member; `None` for any other object.
pub fn status_code_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Option<StatusCode>> {
    let members = &cache(obj.py())?.status_codes;
    Ok(members
        .iter()
        .zip(STATUS_CODES)
        .find(|(m, _)| obj.is(*m))
        .map(|(_, code)| code))
}

/// A new `opentelemetry.trace.Status` (its constructor logs the stock warning when a
/// description accompanies a non-`ERROR` code).
pub fn new_status<'py>(
    py: Python<'py>,
    code: StatusCode,
    description: Option<&str>,
) -> PyResult<Bound<'py, PyAny>> {
    let c = cache(py)?;
    let member = match code {
        StatusCode::Unset => &c.status_codes[0],
        StatusCode::Ok => &c.status_codes[1],
        StatusCode::Error => &c.status_codes[2],
    };
    c.status.bind(py).call1((member.bind(py), description))
}
