// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Sampler bridge: native samplers built from stock Python sampler trees, and a callback
//! sampler for Python `Sampler` objects that cannot be converted.

use crate::convert::enums::kind_to_py;
use crate::convert::trace_state::trace_state_from_py;
use crate::convert::value::{attrs_from, attrs_to_dict};
use crate::errors::set_pending;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyTuple;
use rustotel_core::sampling::{AlwaysRecordSampler, ParentBased, StaticSampler, TraceIdRatioBased};
use rustotel_core::{Decision, Sampler, SamplingParams, SamplingResult};
use std::cell::RefCell;
use std::sync::Arc;

/// A core sampler tree handed to `Provider`; `has_callback` is true when a Python sampler is
/// part of it (the tracer then stashes the original `start_span` arguments, see [`Stash`]).
#[pyclass(name = "Sampler", module = "rustotel._native", frozen)]
pub struct NativeSampler {
    pub inner: Arc<dyn Sampler>,
    pub has_callback: bool,
}

impl NativeSampler {
    fn native(inner: impl Sampler + 'static) -> Self {
        Self {
            inner: Arc::new(inner),
            has_callback: false,
        }
    }
}

/// The Python-level arguments of the `start_span` in progress: stock samplers receive the
/// original `context`, `attributes` and `links` objects, not the converted ones.
pub struct Stash {
    pub context: Option<Py<PyAny>>,
    pub attributes: Option<Py<PyAny>>,
    pub links: Py<PyAny>,
}

thread_local! {
    static STASH: RefCell<Option<Stash>> = const { RefCell::new(None) };
}

/// Keeps a [`Stash`] installed for the current thread; dropping it restores the previous one
/// (a sampler may start a span itself).
#[must_use = "the stash is removed when the guard drops"]
pub struct StashGuard {
    previous: Option<Stash>,
}

impl Stash {
    pub fn install(self) -> StashGuard {
        StashGuard {
            previous: STASH.replace(Some(self)),
        }
    }
}

impl Drop for StashGuard {
    fn drop(&mut self) {
        STASH.set(self.previous.take());
    }
}

/// A sampler that always returns the `Decision` with these `is_recording()` / `is_sampled()`
/// answers; `ValueError` for a sampled decision that does not record.
#[pyfunction]
#[pyo3(signature = (*, recording, sampled))]
pub fn sampler_static(recording: bool, sampled: bool) -> PyResult<NativeSampler> {
    let decision = match (recording, sampled) {
        (false, false) => Decision::Drop,
        (true, false) => Decision::RecordOnly,
        (true, true) => Decision::RecordAndSample,
        (false, true) => {
            return Err(PyValueError::new_err(
                "a sampled decision must also be recording",
            ))
        }
    };
    Ok(NativeSampler::native(StaticSampler { decision }))
}

/// `TraceIdRatioBased(rate)`; `ValueError` for a rate outside `[0, 1]`.
#[pyfunction]
pub fn sampler_ratio(rate: f64) -> PyResult<NativeSampler> {
    let sampler = TraceIdRatioBased::new(rate).map_err(|e| PyValueError::new_err(e.to_string()))?;
    Ok(NativeSampler::native(sampler))
}

/// `ParentBased` over five (native or callback) samplers.
#[pyfunction]
#[pyo3(signature = (*, root, remote_parent_sampled, remote_parent_not_sampled, local_parent_sampled, local_parent_not_sampled))]
pub fn sampler_parent_based(
    root: &NativeSampler,
    remote_parent_sampled: &NativeSampler,
    remote_parent_not_sampled: &NativeSampler,
    local_parent_sampled: &NativeSampler,
    local_parent_not_sampled: &NativeSampler,
) -> NativeSampler {
    let has_callback = [
        root,
        remote_parent_sampled,
        remote_parent_not_sampled,
        local_parent_sampled,
        local_parent_not_sampled,
    ]
    .iter()
    .any(|s| s.has_callback);
    NativeSampler {
        inner: Arc::new(ParentBased {
            root: root.inner.clone(),
            remote_parent_sampled: remote_parent_sampled.inner.clone(),
            remote_parent_not_sampled: remote_parent_not_sampled.inner.clone(),
            local_parent_sampled: local_parent_sampled.inner.clone(),
            local_parent_not_sampled: local_parent_not_sampled.inner.clone(),
        }),
        has_callback,
    }
}

/// `AlwaysRecordSampler(root)` over a (native or callback) sampler.
#[pyfunction]
pub fn sampler_always_record(root: &NativeSampler) -> NativeSampler {
    NativeSampler {
        inner: Arc::new(AlwaysRecordSampler::new(root.inner.clone())),
        has_callback: root.has_callback,
    }
}

/// A sampler that calls `should_sample` of the Python object.
#[pyfunction]
pub fn sampler_callback(obj: Py<PyAny>) -> NativeSampler {
    NativeSampler {
        inner: Arc::new(PySampler { obj }),
        has_callback: true,
    }
}

/// Calls `should_sample`/`get_description` of a Python `Sampler`. An exception from
/// `should_sample` is stored with [`set_pending`] and the span is dropped; `start_span`
/// raises the stored exception.
struct PySampler {
    obj: Py<PyAny>,
}

impl PySampler {
    /// The original `start_span` arguments, or empty ones when no span is being started
    /// through a tracer.
    fn stashed_arguments(py: Python<'_>) -> (Option<Py<PyAny>>, Option<Py<PyAny>>, Py<PyAny>) {
        STASH
            .with_borrow(|stash| {
                stash.as_ref().map(|s| {
                    (
                        s.context.as_ref().map(|c| c.clone_ref(py)),
                        s.attributes.as_ref().map(|a| a.clone_ref(py)),
                        s.links.clone_ref(py),
                    )
                })
            })
            .unwrap_or_else(|| (None, None, PyTuple::empty(py).into_any().unbind()))
    }

    fn call(&self, py: Python<'_>, p: &SamplingParams<'_>) -> PyResult<SamplingResult> {
        let (context, attributes, links) = Self::stashed_arguments(py);
        let attributes = match attributes {
            Some(a) => a,
            None if p.attributes.is_empty() => py.None(),
            None => attrs_to_dict(py, p.attributes.iter())?.into_any().unbind(),
        };
        let result = self.obj.bind(py).call_method1(
            "should_sample",
            (
                context,
                p.trace_id,
                p.name,
                kind_to_py(py, p.kind)?,
                attributes,
                links,
            ),
        )?;
        let decision = result.getattr("decision")?;
        let decision = if !decision.call_method0("is_recording")?.is_truthy()? {
            Decision::Drop
        } else if decision.call_method0("is_sampled")?.is_truthy()? {
            Decision::RecordAndSample
        } else {
            Decision::RecordOnly
        };
        Ok(SamplingResult {
            decision,
            attributes: Some(attrs_from(Some(&result.getattr("attributes")?))?),
            trace_state: Some(trace_state_from_py(&result.getattr("trace_state")?)?),
        })
    }
}

impl Sampler for PySampler {
    fn should_sample(&self, params: &SamplingParams<'_>) -> SamplingResult {
        Python::attach(|py| {
            self.call(py, params).unwrap_or_else(|err| {
                set_pending(err);
                SamplingResult {
                    decision: Decision::Drop,
                    attributes: None,
                    trace_state: None,
                }
            })
        })
    }

    /// Falls back to `"PySampler"` when `get_description` fails: the core only uses the
    /// description for display, and a stored exception here would surface in an unrelated call.
    fn description(&self) -> String {
        Python::attach(|py| {
            self.obj
                .bind(py)
                .call_method0("get_description")
                .and_then(|d| d.extract::<String>())
                .unwrap_or_else(|_| "PySampler".to_owned())
        })
    }
}
