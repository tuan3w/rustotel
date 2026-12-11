// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `rustotel._native`: PyO3 bindings of `rustotel-core`/`rustotel-otlp` behind the standard
//! `opentelemetry-api` (`convert`: Python <-> core values, `span`/`tracer`/`provider`: the
//! native classes, `sampler`/`ids`: Python callbacks into the core, `diag`: core diagnostics ->
//! `logging`). The module/method mapping to the Python SDK is in `porting/py.md`.
//!
//! The module is `gil_used = true` (it re-enables the GIL on free-threaded builds: span state
//! relies on it) and assumes ONE interpreter per process: PyO3 refuses to import it into a
//! subinterpreter, which keeps the process-wide caches in `cache` and `diag` sound. `unsafe` is forbidden in this crate; the PyO3 macros generate their own.

#![forbid(unsafe_code)]

mod asgi;
mod cache;
mod context;
mod convert;
mod diag;
mod errors;
mod ids;
mod provider;
mod sampler;
mod span;
mod sync;
mod tracer;

use pyo3::prelude::*;

#[pymodule(gil_used = true)]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    // resolve the opentelemetry objects now: an incompatible SDK fails the import, not the
    // first span
    cache::cache(m.py())?;
    diag::install();
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_class::<span::Span>()?;
    m.add_class::<tracer::Tracer>()?;
    m.add_class::<tracer::SpanScope>()?;
    m.add_class::<provider::Provider>()?;
    m.add_class::<provider::Processor>()?;
    m.add_class::<provider::OtlpExporter>()?;
    m.add_class::<sampler::NativeSampler>()?;
    m.add_function(wrap_pyfunction!(sampler::sampler_static, m)?)?;
    m.add_function(wrap_pyfunction!(sampler::sampler_ratio, m)?)?;
    m.add_function(wrap_pyfunction!(sampler::sampler_parent_based, m)?)?;
    m.add_function(wrap_pyfunction!(sampler::sampler_always_record, m)?)?;
    m.add_function(wrap_pyfunction!(sampler::sampler_callback, m)?)?;
    m.add_function(wrap_pyfunction!(provider::batch_processor, m)?)?;
    m.add_function(wrap_pyfunction!(provider::simple_processor, m)?)?;
    m.add_function(wrap_pyfunction!(provider::after_fork_child, m)?)?;
    m.add_function(wrap_pyfunction!(diag::mark_shutdown, m)?)?;
    asgi::register(m)?;
    Ok(())
}
