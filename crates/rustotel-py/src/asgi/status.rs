// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! `set_status_code`: the HTTP status of a response on a span and in the metric attributes.

use super::api::api;
use super::attr_to_value;
use super::metrics::{Live, Metrics};
use crate::span::Span;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyInt;
use rustotel_core::{Status, StatusCode, Value};
use rustotel_http::{server_status, HttpStatus, SpanStatusKind, StabilityMode};

/// The recording native span behind `span`, if it is one.
pub(super) fn recording<'py>(span: &Bound<'py, PyAny>) -> Option<Bound<'py, Span>> {
    let native = span.cast::<Span>().ok()?;
    native
        .try_borrow()
        .ok()?
        .is_recording()
        .then(|| native.clone())
}

/// What a response status does to a server span, an event span and the metric attributes. It is
/// worked out once per message and applied to each of them.
pub(super) struct Resolved {
    pub attributes: Vec<(&'static str, Value)>,
    pub status: Status,
}

impl Resolved {
    /// `int(status_code)` and the stock `set_status_code(span, status_code, ..., server_span=True)`
    /// rules; `ValueError` only for an integer that does not fit in 64 bits.
    pub(super) fn new(
        py: Python<'_>,
        status_code: &Bound<'_, PyAny>,
        mode: StabilityMode,
    ) -> PyResult<Self> {
        let text;
        let status = if status_code.is_exact_instance_of::<PyInt>() {
            let code = status_code
                .extract::<i64>()
                .map_err(|_| PyValueError::new_err("HTTP status does not fit in 64 bits"))?;
            HttpStatus::Code(code)
        } else {
            text = status_code.str()?.to_string();
            match api(py)?.builtins(py).call_method1("int", (status_code,)) {
                Ok(value) => HttpStatus::Code(value.extract()?),
                Err(err) if err.is_instance_of::<PyValueError>(py) => HttpStatus::Invalid(&text),
                Err(err) => return Err(err),
            }
        };
        let outcome = server_status(status, mode);
        Ok(Resolved {
            attributes: outcome
                .attrs
                .iter()
                .map(|(key, value)| (*key, attr_to_value(value)))
                .collect(),
            status: Status {
                code: match outcome.status {
                    SpanStatusKind::Error => StatusCode::Error,
                    SpanStatusKind::Unset => StatusCode::Unset,
                },
                description: outcome.description,
            },
        })
    }

    /// The attributes as span start attributes.
    pub(super) fn owned_attributes(&self) -> Vec<(String, Value)> {
        self.attributes
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect()
    }

    /// Sets the attributes and the status on `span` while it records.
    pub(super) fn apply(&self, span: &Bound<'_, PyAny>) -> PyResult<()> {
        let Some(native) = recording(span) else {
            return Ok(());
        };
        Span::with_core(&native, |s| {
            for (key, value) in &self.attributes {
                s.set_attribute(key, value.clone());
            }
            s.set_status(self.status.clone());
        })
    }
}

/// `set_status_code(span, status_code, metric_attributes, mode)` of the ASGI instrumentation
/// (`server_span=True`): sets the status attributes and status on `span` while it records, and
/// adds the status attributes to the metric attributes of the request.
pub(super) fn set_status_code(
    py: Python<'_>,
    span: &Bound<'_, PyAny>,
    status_code: &Bound<'_, PyAny>,
    metrics: Option<(&Metrics, &Live)>,
    mode: StabilityMode,
) -> PyResult<()> {
    let resolved = Resolved::new(py, status_code, mode)?;
    resolved.apply(span)?;
    if let Some((metrics, live)) = metrics {
        metrics.apply_status(py, live, &resolved.attributes)?;
    }
    Ok(())
}
