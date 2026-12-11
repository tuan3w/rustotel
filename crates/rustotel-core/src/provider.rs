// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `TracerProvider` of `sdk/trace/__init__.py` and `SynchronousMultiSpanProcessor`.
//!
//! [`TracerProvider`] is a cheap `Clone`: its state sits behind an `Arc` shared with every tracer
//! and span it creates. [`TracerProvider::tracer`] caches one tracer per scope identity (name,
//! version, schema url, attributes), like `_tracers`. There is no `atexit` hook: the embedding
//! (the Python bindings) calls [`TracerProvider::shutdown`].

use crate::configurator::{default_tracer_configurator, TracerConfig, TracerConfigurator};
use crate::diag;
use crate::env::{process_env, py_strip};
use crate::error::ConfigError;
use crate::guard::{lock, read, write};
use crate::ids::{IdGenerator, RandomIdGenerator};
use crate::limits::SpanLimits;
use crate::processor::SpanProcessor;
use crate::resource::Resource;
use crate::sampling::{self, Sampler};
use crate::scope::InstrumentationScope;
use crate::tracer::Tracer;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

pub(crate) const LOGGER: &str = "opentelemetry.sdk.trace";

/// The registry record of a scope's tracer. It holds no `Tracer`, so a dropped provider is not
/// kept alive by its own registry.
struct TracerEntry {
    scope: Arc<InstrumentationScope>,
    /// `Tracer._tracer_config.is_enabled`, shared with every clone of the tracer.
    enabled: Arc<AtomicBool>,
}

/// State shared by a provider and all its tracers and spans.
pub(crate) struct ProviderShared {
    pub(crate) sampler: Arc<dyn Sampler>,
    pub(crate) id_generator: Arc<dyn IdGenerator>,
    pub(crate) limits: SpanLimits,
    pub(crate) resource: RwLock<Arc<Resource>>,
    /// `SynchronousMultiSpanProcessor._span_processors`: copy-on-write, so an iteration that is
    /// in flight never sees a half-updated list.
    processors: RwLock<Arc<Vec<Arc<dyn SpanProcessor>>>>,
    /// Whether any processor overrides `on_start` or `on_ending` (never lowered again).
    pub(crate) lifecycle_hooks: AtomicBool,
    tracers: Mutex<Vec<TracerEntry>>,
    configurator: Mutex<TracerConfigurator>,
    disabled: bool,
}

impl ProviderShared {
    /// A snapshot of the processor list.
    pub(crate) fn processors(&self) -> Arc<Vec<Arc<dyn SpanProcessor>>> {
        Arc::clone(&read(&self.processors))
    }

    /// `_apply_tracer_configurator`: a failing configurator is logged and replaced by the default.
    fn apply_configurator(&self, scope: &InstrumentationScope) -> TracerConfig {
        let result = (lock(&self.configurator))(scope);
        result.unwrap_or_else(|message| {
            diag::error(
                LOGGER,
                &format!("Failed to create a Tracer Config for {scope}, using default Tracer config: {message}"),
            );
            TracerConfig::default()
        })
    }
}

/// `TracerProvider`: owns the sampler, id generator, limits, resource and span processors, and
/// hands out [`Tracer`]s.
#[derive(Clone)]
pub struct TracerProvider {
    shared: Arc<ProviderShared>,
}

/// Configuration of a [`TracerProvider`]; every unset field takes the SDK's default.
#[derive(Default)]
pub struct TracerProviderBuilder {
    sampler: Option<Arc<dyn Sampler>>,
    id_generator: Option<Arc<dyn IdGenerator>>,
    resource: Option<Resource>,
    limits: Option<SpanLimits>,
    processors: Vec<Arc<dyn SpanProcessor>>,
    disabled: Option<bool>,
    configurator: Option<TracerConfigurator>,
}

impl TracerProviderBuilder {
    /// The sampler; default [`sampling::from_env_or_default`].
    pub fn sampler(mut self, sampler: Arc<dyn Sampler>) -> Self {
        self.sampler = Some(sampler);
        self
    }

    /// The id generator; default [`RandomIdGenerator`].
    pub fn id_generator(mut self, generator: Arc<dyn IdGenerator>) -> Self {
        self.id_generator = Some(generator);
        self
    }

    /// The resource; default `Resource::create(&[])` (environment detectors).
    pub fn resource(mut self, resource: Resource) -> Self {
        self.resource = Some(resource);
        self
    }

    /// The span limits; default [`SpanLimits::from_env`].
    pub fn span_limits(mut self, limits: SpanLimits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// Registers a span processor; processors run in registration order.
    pub fn span_processor(mut self, processor: Arc<dyn SpanProcessor>) -> Self {
        self.processors.push(processor);
        self
    }

    /// Whether the SDK is disabled; default `OTEL_SDK_DISABLED` (`environ.get(...).lower().strip()
    /// == "true"`). A disabled provider hands out tracers that never record.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = Some(disabled);
        self
    }

    /// The tracer configurator (`_tracer_configurator`); default: every tracer enabled.
    pub fn tracer_configurator(mut self, configurator: TracerConfigurator) -> Self {
        self.configurator = Some(configurator);
        self
    }

    /// `TracerProvider.__init__`: resolves the id generator, resource, sampler and limits in the
    /// SDK's order. The error is the `ValueError` the Python constructor raises (a bad sampler
    /// ratio or span limit in the environment).
    pub fn build(self) -> Result<TracerProvider, ConfigError> {
        let id_generator = self
            .id_generator
            .unwrap_or_else(|| Arc::new(RandomIdGenerator));
        let resource = self
            .resource
            .unwrap_or_else(|| Resource::create(Vec::new(), None));
        let sampler = match self.sampler {
            Some(sampler) => sampler,
            None => sampling::from_env_or_default(),
        };
        let limits = match self.limits {
            Some(limits) => limits,
            None => SpanLimits::from_env()?,
        };
        let disabled = self.disabled.unwrap_or_else(|| {
            process_env("OTEL_SDK_DISABLED")
                .is_some_and(|value| py_strip(&value.to_lowercase()) == "true")
        });
        let lifecycle_hooks = self.processors.iter().any(|p| p.has_lifecycle_hooks());
        Ok(TracerProvider {
            shared: Arc::new(ProviderShared {
                sampler,
                id_generator,
                limits,
                resource: RwLock::new(Arc::new(resource)),
                processors: RwLock::new(Arc::new(self.processors)),
                lifecycle_hooks: AtomicBool::new(lifecycle_hooks),
                tracers: Mutex::new(Vec::new()),
                configurator: Mutex::new(
                    self.configurator
                        .unwrap_or_else(default_tracer_configurator),
                ),
                disabled,
            }),
        })
    }
}

impl TracerProvider {
    /// A builder with every option at its default.
    pub fn builder() -> TracerProviderBuilder {
        TracerProviderBuilder::default()
    }

    /// `get_tracer`: the tracer of `scope`, created on first request and cached by scope
    /// equality. An empty name is accepted after an error log, like the SDK.
    ///
    /// A disabled provider returns an uncached tracer whose spans are always
    /// `NonRecording(INVALID_SPAN_CONTEXT)` (`NoOpTracer`); see
    /// [`is_disabled`](Self::is_disabled) for bindings that prefer the API's own no-op tracer.
    pub fn tracer(&self, scope: InstrumentationScope) -> Tracer {
        let shared = &self.shared;
        if shared.disabled {
            return Tracer::no_op(Arc::clone(shared), Arc::new(scope));
        }
        if scope.name.is_empty() {
            diag::error(LOGGER, "get_tracer called with missing module name.");
        }
        let mut tracers = lock(&shared.tracers);
        if let Some(entry) = tracers.iter().find(|e| *e.scope == scope) {
            return Tracer::active(
                Arc::clone(shared),
                Arc::clone(&entry.scope),
                Arc::clone(&entry.enabled),
            );
        }
        let config = shared.apply_configurator(&scope);
        let scope = Arc::new(scope);
        let enabled = Arc::new(AtomicBool::new(config.is_enabled));
        tracers.push(TracerEntry {
            scope: Arc::clone(&scope),
            enabled: Arc::clone(&enabled),
        });
        Tracer::active(Arc::clone(shared), scope, enabled)
    }

    /// Whether `OTEL_SDK_DISABLED` (or [`TracerProviderBuilder::disabled`]) disabled the provider
    /// when it was built.
    pub fn is_disabled(&self) -> bool {
        self.shared.disabled
    }

    /// The sampler of every tracer.
    pub fn sampler(&self) -> &Arc<dyn Sampler> {
        &self.shared.sampler
    }

    /// The id generator of every tracer.
    pub fn id_generator(&self) -> &Arc<dyn IdGenerator> {
        &self.shared.id_generator
    }

    /// The resolved span limits.
    pub fn span_limits(&self) -> &SpanLimits {
        &self.shared.limits
    }

    /// The current resource (see [`update_resource`](Self::update_resource)).
    pub fn resource(&self) -> Arc<Resource> {
        Arc::clone(&read(&self.shared.resource))
    }

    /// `_update_resource`: merges `resource` over the current one. Tracers and spans started
    /// afterwards use the result; spans already started keep the old one.
    pub fn update_resource(&self, resource: &Resource) {
        let mut current = write(&self.shared.resource);
        let merged = current.merge(resource);
        *current = Arc::new(merged);
    }

    /// `_handle_fork`: call in the child after `fork()` (`os.register_at_fork`) to refresh the
    /// process-dependent resource attributes (`process.pid`), and call
    /// [`crate::ids::after_fork_child`] once per process.
    ///
    /// Python also re-creates `self._tracers_lock`; a Rust `Mutex` cannot be replaced, so a fork
    /// landing while another thread holds the registry lock would leave it locked in the child.
    /// Its critical sections are a few instructions long, which makes that acceptable.
    pub fn after_fork_child(&self) {
        self.update_resource(&Resource::process_dependent());
    }

    /// `_set_tracer_configurator`: replaces the configurator and re-applies it to every existing
    /// tracer.
    pub fn set_tracer_configurator(&self, configurator: TracerConfigurator) {
        *lock(&self.shared.configurator) = configurator;
        for entry in lock(&self.shared.tracers).iter() {
            let config = self.shared.apply_configurator(&entry.scope);
            entry.enabled.store(config.is_enabled, Ordering::Relaxed);
        }
    }

    /// `add_span_processor`: appends to the copy-on-write list. Spans already in flight see it
    /// too, since they read the live list when they end.
    pub fn add_span_processor(&self, processor: Arc<dyn SpanProcessor>) {
        // raised before the processor is listed: a span ending in between may call a hook that
        // is not there yet, never miss one that is
        if processor.has_lifecycle_hooks() {
            self.shared.lifecycle_hooks.store(true, Ordering::Release);
        }
        Arc::make_mut(&mut write(&self.shared.processors)).push(processor);
    }

    /// `SynchronousMultiSpanProcessor.force_flush`: flushes the processors sequentially against
    /// one shared deadline, each getting the remaining time truncated to whole milliseconds. A
    /// processor reached after the deadline is skipped and the result is `false`; so is a
    /// processor answering `false`, which does not stop the loop.
    pub fn force_flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut all_flushed = true;
        for processor in self.shared.processors().iter() {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining_ms = u64::try_from((deadline - now).as_millis()).unwrap_or(u64::MAX);
            all_flushed &= processor.force_flush(Duration::from_millis(remaining_ms));
        }
        all_flushed
    }

    /// `SynchronousMultiSpanProcessor.shutdown`: shuts every processor down, sequentially.
    pub fn shutdown(&self) {
        for processor in self.shared.processors().iter() {
            processor.shutdown();
        }
    }
}
