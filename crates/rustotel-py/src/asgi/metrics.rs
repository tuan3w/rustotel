// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! The HTTP server metrics of the ASGI instrumentation: `http.server.duration` and
//! `http.server.request.duration`, the request and response sizes, `http.server.active_requests`.
//!
//! The instruments come from the caller's meter and are used through the metrics API, so any
//! `MeterProvider` works. While the meter cannot export anything (a no-op meter, or a proxy
//! meter whose provider is not set yet) nothing is computed or recorded.

use crate::convert::value::value_to_py;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use rustotel_core::Value;
use rustotel_http::{
    StabilityMode, ACTIVE_REQUESTS_KEYS_NEW, ACTIVE_REQUESTS_KEYS_OLD, DURATION_KEYS_NEW,
    DURATION_KEYS_OLD,
};

/// The instruments the stock `OpenTelemetryMiddleware.__init__` creates. The old-convention
/// ones exist when the mode reports the old attributes, the new ones when it reports new.
pub(super) struct Instruments {
    pub duration_old: Option<Py<PyAny>>,
    pub duration_new: Option<Py<PyAny>>,
    pub response_size_old: Option<Py<PyAny>>,
    pub response_size_new: Option<Py<PyAny>>,
    pub request_size_old: Option<Py<PyAny>>,
    pub request_size_new: Option<Py<PyAny>>,
    pub active_requests: Py<PyAny>,
}

enum Gate {
    Off,
    On,
    /// A proxy meter becomes live once its `_real_meter` is set.
    Proxy(Py<PyAny>),
}

pub(super) struct Metrics {
    instruments: Instruments,
    gate: Gate,
    mode: StabilityMode,
}

/// What is known about a request when it ends.
pub(super) struct Outcome<'a> {
    pub seconds: f64,
    /// The route template (`http.target` of the old-convention metrics).
    pub target: Option<&'a str>,
    pub response_size: Option<i64>,
    pub request_size: Option<i64>,
}

/// The attribute dicts of one request, shared by every record call of that request.
pub(super) struct Live {
    active: Py<PyDict>,
    duration_old: Option<Py<PyDict>>,
    duration_new: Option<Py<PyDict>>,
}

fn filtered<'py>(
    py: Python<'py>,
    attributes: &[(String, Value)],
    keys: &[&str],
) -> PyResult<Bound<'py, PyDict>> {
    let dict = PyDict::new(py);
    for (key, value) in attributes {
        if keys.contains(&key.as_str()) {
            dict.set_item(key, value_to_py(py, value)?)?;
        }
    }
    Ok(dict)
}

impl Metrics {
    pub(super) fn new(
        py: Python<'_>,
        meter: &Bound<'_, PyAny>,
        instruments: Instruments,
        mode: StabilityMode,
    ) -> PyResult<Self> {
        let metrics = py.import("opentelemetry.metrics")?;
        let gate = if meter.is_instance(&metrics.getattr("NoOpMeter")?)? {
            Gate::Off
        } else if meter.is_instance(
            &py.import("opentelemetry.metrics._internal")?
                .getattr("_ProxyMeter")?,
        )? {
            Gate::Proxy(meter.clone().unbind())
        } else {
            Gate::On
        };
        Ok(Metrics {
            instruments,
            gate,
            mode,
        })
    }

    fn is_live(&self, py: Python<'_>) -> PyResult<bool> {
        match &self.gate {
            Gate::Off => Ok(false),
            Gate::On => Ok(true),
            Gate::Proxy(meter) => Ok(!meter.bind(py).getattr("_real_meter")?.is_none()),
        }
    }

    /// Builds the attribute dicts of a request; `None` while metrics are not live.
    /// `attributes` is the request's attribute list in stock `dict` order.
    pub(super) fn prepare(
        &self,
        py: Python<'_>,
        attributes: &[(String, Value)],
    ) -> PyResult<Option<Live>> {
        if !self.is_live(py)? {
            return Ok(None);
        }
        let active = PyDict::new(py);
        if self.mode.report_old() {
            for (k, v) in filtered(py, attributes, ACTIVE_REQUESTS_KEYS_OLD)?.iter() {
                active.set_item(k, v)?;
            }
        }
        if self.mode.report_new() {
            for (k, v) in filtered(py, attributes, ACTIVE_REQUESTS_KEYS_NEW)?.iter() {
                active.set_item(k, v)?;
            }
        }
        Ok(Some(Live {
            active: active.unbind(),
            duration_old: match self.instruments.duration_old {
                Some(_) => Some(filtered(py, attributes, DURATION_KEYS_OLD)?.unbind()),
                None => None,
            },
            duration_new: match self.instruments.duration_new {
                Some(_) => Some(filtered(py, attributes, DURATION_KEYS_NEW)?.unbind()),
                None => None,
            },
        }))
    }

    /// Counts the request as active.
    pub(super) fn activate(&self, py: Python<'_>, live: &Live) -> PyResult<()> {
        self.instruments
            .active_requests
            .bind(py)
            .call_method1("add", (1, live.active.bind(py)))?;
        Ok(())
    }

    /// The `metrics_attributes` side of `set_status_code`: the status attributes join the
    /// duration attributes of the request.
    pub(super) fn apply_status(
        &self,
        py: Python<'_>,
        live: &Live,
        attributes: &[(&'static str, Value)],
    ) -> PyResult<()> {
        for (key, value) in attributes {
            let value = value_to_py(py, value)?;
            if let Some(dict) = &live.duration_old {
                if DURATION_KEYS_OLD.contains(key) {
                    dict.bind(py).set_item(key, &value)?;
                }
            }
            if let Some(dict) = &live.duration_new {
                if DURATION_KEYS_NEW.contains(key) {
                    dict.bind(py).set_item(key, &value)?;
                }
            }
        }
        Ok(())
    }

    /// Everything the stock `finally` block records for an HTTP request, in its order.
    pub(super) fn finish(
        &self,
        py: Python<'_>,
        live: &Live,
        span_ctx: &Bound<'_, PyAny>,
        outcome: Outcome<'_>,
    ) -> PyResult<()> {
        let Outcome {
            seconds,
            target,
            response_size,
            request_size,
        } = outcome;
        let old = live.duration_old.as_ref().map(|d| d.bind(py));
        if let (Some(old), Some(target)) = (old, target) {
            old.set_item("http.target", target)?;
        }
        let new = live.duration_new.as_ref().map(|d| d.bind(py));
        let record = |instrument: &Option<Py<PyAny>>, amount: Bound<'_, PyAny>, attrs| match (
            instrument, attrs,
        ) {
            (Some(instrument), Some(attrs)) => instrument
                .bind(py)
                .call_method1("record", (amount, attrs, span_ctx))
                .map(drop),
            _ => Ok(()),
        };
        let i = &self.instruments;
        // `max(round(seconds * 1000), 0)`: Python rounds half to even
        let millis = (seconds * 1000.0).round_ties_even().max(0.0) as i64;
        record(&i.duration_old, millis.into_pyobject(py)?.into_any(), old)?;
        record(
            &i.duration_new,
            seconds.max(0.0).into_pyobject(py)?.into_any(),
            new,
        )?;
        i.active_requests
            .bind(py)
            .call_method1("add", (-1, live.active.bind(py)))?;
        if let Some(size) = response_size.filter(|s| *s != 0) {
            record(
                &i.response_size_old,
                size.into_pyobject(py)?.into_any(),
                old,
            )?;
            record(
                &i.response_size_new,
                size.into_pyobject(py)?.into_any(),
                new,
            )?;
        }
        if let Some(size) = request_size {
            record(&i.request_size_old, size.into_pyobject(py)?.into_any(), old)?;
            record(&i.request_size_new, size.into_pyobject(py)?.into_any(), new)?;
        }
        Ok(())
    }
}
