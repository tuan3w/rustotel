// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `_native.Provider` (the core `TracerProvider` plus the Python processors), the native OTLP
//! exporter / processors and process-level hooks. The Python `TracerProvider`
//! (`python/rustotel/provider.py`) is the `opentelemetry.trace.TracerProvider` on top of it.

use crate::convert::value::attrs_from;
use crate::ids::PyIdGenerator;
use crate::sampler::NativeSampler;
use crate::span::Processors;
use crate::sync::MutexExt;
use crate::tracer::Tracer;
use pyo3::exceptions::{PyNotImplementedError, PyRuntimeError, PyValueError};
use pyo3::gc::PyVisit;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict};
use pyo3::PyTraverseError;
use rustotel_core::batch::{BatchConfig, BatchSpanProcessor, BatchStats};
use rustotel_core::processor::SimpleSpanProcessor;
use rustotel_core::{
    InstrumentationScope, Resource, SpanExporter, SpanLimits, SpanProcessor,
    TracerProvider as CoreProvider,
};
use rustotel_otlp::{
    Compression, ConfigError, GrpcConfig, OtlpConfig, OtlpGrpcExporter, OtlpHttpExporter,
};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Longest timeout accepted from Python (about a century). Larger values saturate: the core
/// adds timeouts to `Instant::now()`, which overflows (panics) for absurd durations.
const MAX_TIMEOUT: Duration = Duration::from_secs(100 * 365 * 24 * 3600);

/// Python seconds (`float`) as a `Duration`: negative and NaN are zero, huge or infinite
/// values saturate at [`MAX_TIMEOUT`] (`Duration::from_secs_f64` would panic on them).
fn duration_from_secs(seconds: f64) -> Duration {
    Duration::try_from_secs_f64(seconds.max(0.0)).map_or(MAX_TIMEOUT, |d| d.min(MAX_TIMEOUT))
}

fn duration_from_millis(millis: f64) -> Duration {
    duration_from_secs(millis / 1000.0)
}

fn value_error(err: impl std::fmt::Display) -> PyErr {
    PyValueError::new_err(err.to_string())
}

/// A native OTLP exporter (HTTP/protobuf or gRPC). It can only be moved into one native
/// processor.
#[pyclass(name = "OtlpExporter", module = "rustotel._native")]
pub struct OtlpExporter {
    exporter: Mutex<Option<Box<dyn SpanExporter>>>,
}

fn headers_from_py(headers: &Bound<'_, PyAny>) -> PyResult<Vec<(String, String)>> {
    headers
        .call_method0("items")?
        .try_iter()?
        .map(|pair| pair?.extract::<(String, String)>())
        .collect()
}

/// `Compression` as a string (`"gzip"`, `"deflate"`, `"none"`, any case) or an enum member
/// whose `.value` is one.
fn compression_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Compression> {
    let name = match obj.extract::<String>() {
        Ok(name) => name,
        Err(_) => obj.getattr("value")?.extract::<String>()?,
    };
    match name.to_ascii_lowercase().as_str() {
        "gzip" => Ok(Compression::Gzip),
        "deflate" => Ok(Compression::Deflate),
        "none" | "" => Ok(Compression::None),
        other => Err(PyValueError::new_err(format!(
            "unsupported compression {other:?}"
        ))),
    }
}

#[pymethods]
impl OtlpExporter {
    /// `OTEL_EXPORTER_OTLP_*` from the environment unless overridden; `timeout` in seconds like
    /// the stock exporters. `protocol` is `"http/protobuf"` (plain `http://` endpoints, `endpoint`
    /// the full URL) or `"grpc"` (plaintext, `endpoint` as in the stock gRPC exporter, `insecure`
    /// like its argument); `None` reads `OTEL_EXPORTER_OTLP_(TRACES_)PROTOCOL`. Raises
    /// `NotImplementedError` for what only the stock exporters do (TLS). Only `endpoint` may be
    /// positional: the stock exporters' later parameters are in a different order.
    /// `max_request_size` (HTTP only, like the stock HTTP exporter's) is the largest serialized
    /// request, measured before compression; zero or negative disables the limit.
    #[new]
    #[pyo3(signature = (endpoint=None, *, headers=None, timeout=None, compression=None, protocol=None, insecure=None, max_request_size=None))]
    fn new(
        endpoint: Option<String>,
        headers: Option<&Bound<'_, PyAny>>,
        timeout: Option<f64>,
        compression: Option<&Bound<'_, PyAny>>,
        protocol: Option<String>,
        insecure: Option<bool>,
        max_request_size: Option<i128>,
    ) -> PyResult<OtlpExporter> {
        let headers = headers
            .filter(|h| !h.is_none())
            .map(headers_from_py)
            .transpose()?;
        let compression = compression
            .filter(|c| !c.is_none())
            .map(compression_from_py)
            .transpose()?;
        let protocol = protocol.unwrap_or_else(protocol_from_env);
        let exporter: Box<dyn SpanExporter> = match protocol.trim() {
            "http/protobuf" => {
                if insecure.is_some() {
                    return Err(PyValueError::new_err(
                        "insecure applies to the gRPC exporter only",
                    ));
                }
                Box::new(http_exporter(
                    endpoint,
                    headers,
                    timeout,
                    compression,
                    max_request_size,
                )?)
            }
            "grpc" if max_request_size.is_some() => {
                return Err(PyValueError::new_err(
                    "max_request_size applies to the HTTP exporter only",
                ))
            }
            "grpc" => Box::new(grpc_exporter(
                endpoint,
                headers,
                timeout,
                compression,
                insecure,
            )?),
            other => {
                return Err(PyValueError::new_err(format!(
                    "unsupported OTLP protocol {other:?}: expected \"grpc\" or \"http/protobuf\""
                )))
            }
        };
        Ok(OtlpExporter {
            exporter: Mutex::new(Some(exporter)),
        })
    }
}

/// `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL`, else `OTEL_EXPORTER_OTLP_PROTOCOL`, else
/// `http/protobuf`.
fn protocol_from_env() -> String {
    [
        "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL",
        "OTEL_EXPORTER_OTLP_PROTOCOL",
    ]
    .iter()
    .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
    .unwrap_or_else(|| "http/protobuf".to_owned())
}

/// A `ConfigError` as `NotImplementedError` when only the stock exporter can honour the
/// configuration, `ValueError` when it is invalid.
fn config_error(err: ConfigError) -> PyErr {
    match err {
        ConfigError::Unsupported { .. } => PyNotImplementedError::new_err(err.to_string()),
        other => value_error(other),
    }
}

fn checked_timeout(seconds: f64) -> PyResult<Duration> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(PyValueError::new_err(
            "timeout must be a non-negative number of seconds",
        ));
    }
    Ok(duration_from_secs(seconds))
}

fn http_exporter(
    endpoint: Option<String>,
    headers: Option<Vec<(String, String)>>,
    timeout: Option<f64>,
    compression: Option<Compression>,
    max_request_size: Option<i128>,
) -> PyResult<OtlpHttpExporter> {
    let mut config = OtlpConfig::from_env().map_err(config_error)?;
    // Python's `endpoint or <environment>`: an empty endpoint is not given
    if let Some(endpoint) = endpoint.filter(|endpoint| !endpoint.is_empty()) {
        config.endpoint = endpoint;
    }
    if let Some(headers) = headers {
        config.merge_headers(headers);
    }
    if let Some(size) = max_request_size {
        config.max_request_size =
            i64::try_from(size.clamp(i128::from(i64::MIN), i128::from(i64::MAX)))
                .unwrap_or(i64::MAX);
    }
    if let Some(seconds) = timeout {
        config.timeout = checked_timeout(seconds)?;
    }
    if let Some(compression) = compression {
        config.compression = compression;
    }
    OtlpHttpExporter::new(config).map_err(config_error)
}

fn grpc_exporter(
    endpoint: Option<String>,
    headers: Option<Vec<(String, String)>>,
    timeout: Option<f64>,
    compression: Option<Compression>,
    insecure: Option<bool>,
) -> PyResult<OtlpGrpcExporter> {
    let mut config = GrpcConfig::from_env().map_err(config_error)?;
    if let Some(endpoint) = endpoint {
        config.endpoint = endpoint;
    }
    if insecure.is_some() {
        config.insecure = insecure;
    }
    if let Some(headers) = headers {
        config.headers = headers;
    }
    // Python's `timeout or environment`: zero means "not given".
    if let Some(seconds) = timeout
        .map(checked_timeout)
        .transpose()?
        .filter(|t| !t.is_zero())
    {
        config.timeout = seconds;
    }
    if let Some(compression) = compression {
        config.compression = compression;
    }
    OtlpGrpcExporter::new(config).map_err(config_error)
}

fn take_exporter(exporter: &OtlpExporter) -> PyResult<Box<dyn SpanExporter>> {
    exporter
        .exporter
        .lock_recover()
        .take()
        .ok_or_else(|| PyRuntimeError::new_err("OTLP exporter already attached to a processor"))
}

/// A native span processor (batch or simple) usable with `TracerProvider.add_span_processor`.
#[pyclass(name = "Processor", module = "rustotel._native", frozen)]
pub struct Processor {
    inner: Arc<dyn SpanProcessor>,
    /// The same processor when it is a batch processor (for `stats`).
    bsp: Option<Arc<BatchSpanProcessor>>,
    /// Whether `on_end` can block (the simple processor exports synchronously): `Span.end` then
    /// releases the GIL around the native processors.
    may_block_on_end: bool,
}

#[pymethods]
impl Processor {
    fn shutdown(&self, py: Python<'_>) {
        py.detach(|| self.inner.shutdown());
    }

    #[pyo3(signature = (timeout_millis=30000.0))]
    fn force_flush(&self, py: Python<'_>, timeout_millis: f64) -> bool {
        let timeout = duration_from_millis(timeout_millis);
        py.detach(|| self.inner.force_flush(timeout))
    }

    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        batch_stats(py, self.bsp.as_slice())
    }
}

/// The counters of `bsps`, summed (high-water marks: maximum), as a dict. With the
/// `exported`, `dropped`, `failed`, `discarded_at_fork`, `in_flight` and `queue_len` counters
/// every accepted span is counted exactly once.
fn batch_stats<'py>(
    py: Python<'py>,
    bsps: &[Arc<BatchSpanProcessor>],
) -> PyResult<Bound<'py, PyDict>> {
    let mut total = BatchStats::default();
    for stats in bsps.iter().map(|b| b.stats()) {
        total.exported += stats.exported;
        total.dropped += stats.dropped;
        total.failed += stats.failed;
        total.discarded_at_fork += stats.discarded_at_fork;
        total.export_errors += stats.export_errors;
        total.queue_high_water = total.queue_high_water.max(stats.queue_high_water);
        total.in_flight += stats.in_flight;
        total.queue_len += stats.queue_len;
    }
    let dict = PyDict::new(py);
    dict.set_item("exported", total.exported)?;
    dict.set_item("dropped", total.dropped)?;
    dict.set_item("failed", total.failed)?;
    dict.set_item("discarded_at_fork", total.discarded_at_fork)?;
    dict.set_item("export_errors", total.export_errors)?;
    dict.set_item("queue_high_water", total.queue_high_water)?;
    dict.set_item("in_flight", total.in_flight)?;
    dict.set_item("queue_len", total.queue_len)?;
    Ok(dict)
}

/// A Python `int` as a size; negative values become 0, which the core's validation rejects.
fn size_from_int(value: i64) -> usize {
    usize::try_from(value.max(0)).unwrap_or(usize::MAX)
}

/// A native `BatchSpanProcessor` around the exporter (which it takes over). `None` options
/// read `OTEL_BSP_*`; the `ValueError` messages are the stock ones.
#[pyfunction]
#[pyo3(signature = (exporter, *, max_queue_size=None, schedule_delay_millis=None, max_export_batch_size=None, export_timeout_millis=None))]
pub fn batch_processor(
    exporter: &OtlpExporter,
    max_queue_size: Option<i64>,
    schedule_delay_millis: Option<f64>,
    max_export_batch_size: Option<i64>,
    export_timeout_millis: Option<f64>,
) -> PyResult<Processor> {
    let mut config = BatchConfig::from_env().map_err(value_error)?;
    if let Some(v) = max_queue_size {
        config.max_queue_size = size_from_int(v);
    }
    if let Some(v) = schedule_delay_millis {
        config.schedule_delay = duration_from_millis(v);
    }
    if let Some(v) = max_export_batch_size {
        config.max_export_batch_size = size_from_int(v);
    }
    if let Some(v) = export_timeout_millis {
        config.export_timeout = duration_from_millis(v);
    }
    // validated before the exporter is taken, so a rejected call leaves it reusable
    config.validate().map_err(value_error)?;
    let bsp = BatchSpanProcessor::new(take_exporter(exporter)?, config)
        .map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    Ok(Processor {
        inner: bsp.clone(),
        bsp: Some(bsp),
        may_block_on_end: false,
    })
}

/// A native `SimpleSpanProcessor` around the exporter (which it takes over).
#[pyfunction]
pub fn simple_processor(exporter: &OtlpExporter) -> PyResult<Processor> {
    Ok(Processor {
        inner: Arc::new(SimpleSpanProcessor::new(take_exporter(exporter)?)),
        bsp: None,
        may_block_on_end: true,
    })
}

/// `os.register_at_fork(after_in_child=...)` target: reseed the id generators, forget the
/// logging calls of vanished threads and restart the batch workers in the forked child.
#[pyfunction]
pub fn after_fork_child() {
    rustotel_core::ids::after_fork_child();
    crate::diag::after_fork_child();
    rustotel_core::batch::after_fork_child();
}

/// The core `TracerProvider` plus the Python `SpanProcessor`s (called after native ones).
#[pyclass(name = "Provider", module = "rustotel._native", frozen)]
pub struct Provider {
    core: CoreProvider,
    procs: Py<Processors>,
    has_callback: bool,
    /// The resolved `max_span_attributes`, for the tracers' [`Tracer::attributes_need_reapplying`].
    span_attribute_limit: Option<usize>,
    bsps: Mutex<Vec<Arc<BatchSpanProcessor>>>,
}

fn resource_from(attrs: &Bound<'_, PyAny>, schema_url: Option<&str>) -> PyResult<Resource> {
    let schema = schema_url.filter(|s| !s.is_empty());
    Ok(Resource::new(attrs_from(Some(attrs))?, schema))
}

/// The eight limits of a stock `SpanLimits` object (already resolved against the environment).
fn span_limits_from_py(limits: &Bound<'_, PyAny>) -> PyResult<SpanLimits> {
    let limit = |name: &str| limits.getattr(name)?.extract::<Option<usize>>();
    Ok(SpanLimits {
        max_events: limit("max_events")?,
        max_links: limit("max_links")?,
        max_attributes: limit("max_attributes")?,
        max_span_attributes: limit("max_span_attributes")?,
        max_event_attributes: limit("max_event_attributes")?,
        max_link_attributes: limit("max_link_attributes")?,
        max_attribute_length: limit("max_attribute_length")?,
        max_span_attribute_length: limit("max_span_attribute_length")?,
    })
}

#[pymethods]
impl Provider {
    #[new]
    fn new(
        py: Python<'_>,
        resource_attributes: &Bound<'_, PyAny>,
        resource_schema_url: Option<&str>,
        sampler: &NativeSampler,
        id_generator: Option<Py<PyAny>>,
        span_limits: &Bound<'_, PyAny>,
    ) -> PyResult<Provider> {
        let limits = span_limits_from_py(span_limits)?;
        let span_attribute_limit = limits.max_span_attributes;
        let mut builder = CoreProvider::builder()
            .sampler(sampler.inner.clone())
            .resource(resource_from(resource_attributes, resource_schema_url)?)
            .span_limits(limits);
        if let Some(generator) = id_generator {
            builder = builder.id_generator(Arc::new(PyIdGenerator::new(generator)));
        }
        Ok(Provider {
            core: builder.build().map_err(value_error)?,
            procs: Py::new(py, Processors::default())?,
            has_callback: sampler.has_callback,
            span_attribute_limit,
            bsps: Mutex::new(Vec::new()),
        })
    }

    #[pyo3(signature = (*, scope, resource, config, sampler, id_generator))]
    fn tracer(
        &self,
        py: Python<'_>,
        scope: Py<PyAny>,
        resource: Py<PyAny>,
        config: Py<PyAny>,
        sampler: Py<PyAny>,
        id_generator: Py<PyAny>,
    ) -> PyResult<Tracer> {
        let s = scope.bind(py);
        let name: String = s.getattr("name")?.extract()?;
        let version: Option<String> = s.getattr("version")?.extract()?;
        let schema_url: Option<String> = s.getattr("schema_url")?.extract()?;
        let attrs = attrs_from(Some(&s.getattr("attributes")?))?;
        let core_scope = InstrumentationScope::with_attributes(
            &name,
            version.as_deref(),
            schema_url.as_deref(),
            attrs,
        );
        // the Python provider already logged the empty-name error: do not repeat it
        let (core, _) = rustotel_core::diag::capture(|| self.core.tracer(core_scope));
        Ok(Tracer {
            core,
            scope,
            resource: RwLock::new(resource),
            procs: self.procs.clone_ref(py),
            enabled: AtomicBool::new(config.bind(py).getattr("is_enabled")?.is_truthy()?),
            config: RwLock::new(config),
            stash_needed: self.has_callback,
            attribute_limit: self.span_attribute_limit,
            sampler,
            id_generator,
        })
    }

    fn add_native_processor(&self, processor: &Processor) {
        if let Some(bsp) = &processor.bsp {
            self.bsps.lock_recover().push(bsp.clone());
        }
        if processor.may_block_on_end {
            self.procs.get().set_native_may_block();
        }
        self.core.add_span_processor(processor.inner.clone());
    }

    fn add_python_processor(&self, py: Python<'_>, processor: Py<PyAny>) {
        self.procs.get().push(py, processor);
    }

    fn update_resource(
        &self,
        attributes: &Bound<'_, PyAny>,
        schema_url: Option<&str>,
    ) -> PyResult<()> {
        self.core
            .update_resource(&resource_from(attributes, schema_url)?);
        Ok(())
    }

    /// Native processors first (the GIL is released while they flush), then the Python ones;
    /// one shared deadline. A Python processor reached after the deadline is skipped (`False`),
    /// the others get the remaining whole milliseconds; only a result that `is False` counts
    /// as failed, like `SynchronousMultiSpanProcessor`.
    fn force_flush(&self, py: Python<'_>, timeout_millis: f64) -> PyResult<bool> {
        let total = duration_from_millis(timeout_millis);
        let start = Instant::now();
        let mut all_flushed = py.detach(|| self.core.force_flush(total));
        for processor in self.procs.get().snapshot().iter() {
            let Some(remaining) = total.checked_sub(start.elapsed()).filter(|d| !d.is_zero())
            else {
                return Ok(false);
            };
            let remaining_ms = u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX);
            let flushed = processor
                .bind(py)
                .call_method1("force_flush", (remaining_ms,))?;
            if flushed.is(PyBool::new(py, false)) {
                all_flushed = false;
            }
        }
        Ok(all_flushed)
    }

    fn shutdown(&self, py: Python<'_>) -> PyResult<()> {
        py.detach(|| self.core.shutdown());
        for processor in self.procs.get().snapshot().iter() {
            processor.bind(py).call_method0("shutdown")?;
        }
        Ok(())
    }

    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let bsps = self.bsps.lock_recover().clone();
        batch_stats(py, &bsps)
    }

    /// The Python `sampler`/`id_generator` callbacks are owned by the core and are not visible
    /// here: a cycle that runs through one of them is not collected.
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.procs)
    }
}
