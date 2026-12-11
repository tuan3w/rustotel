// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Samplers: `sdk/trace/sampling.py`.
//!
//! Deviations from Python: a sampler receives the already extracted *parent span context*
//! ([`SamplingParams::parent`]) instead of a `Context`, and `TraceIdRatioBased`'s bound is a
//! `u128` because it can be 2**64.

use crate::diag;
use crate::env::{process_env, EnvLookup};
use crate::error::ConfigError;
use crate::tracestate::TraceState;
use crate::types::{Link, SpanContext, SpanKind, TraceId};
use crate::value::{py_float_repr, Value};
use std::sync::Arc;

const LOGGER: &str = "opentelemetry.sdk.trace.sampling";

/// What the tracer does with a span (`Decision`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Not recorded, not sampled: the span is non-recording.
    Drop,
    /// Recorded (processors see it) but the sampled flag stays unset.
    RecordOnly,
    /// Recorded and sampled.
    RecordAndSample,
}

impl Decision {
    /// Whether the span records data (`Decision.is_recording`).
    pub fn is_recording(self) -> bool {
        matches!(self, Decision::RecordOnly | Decision::RecordAndSample)
    }

    /// Whether the sampled trace flag is set (`Decision.is_sampled`).
    pub fn is_sampled(self) -> bool {
        matches!(self, Decision::RecordAndSample)
    }
}

/// Arguments of `Sampler.should_sample`.
pub struct SamplingParams<'a> {
    /// The parent span context, valid or not; `None` when the span has no parent at all.
    pub parent: Option<&'a SpanContext>,
    /// Id of the trace the span belongs to (freshly generated for a root span).
    pub trace_id: TraceId,
    /// Span name.
    pub name: &'a str,
    /// Span kind.
    pub kind: SpanKind,
    /// The attributes passed to `start_span`, uncleaned, as the SDK hands them to the sampler.
    pub attributes: &'a [(String, Value)],
    /// The links passed to `start_span`.
    pub links: &'a [Link],
}

/// `SamplingResult`.
#[derive(Clone, Debug)]
pub struct SamplingResult {
    /// The decision.
    pub decision: Decision,
    /// `None`: the span keeps the attributes passed to `start_span` (what every built-in sampler
    /// returns for a recorded span). `Some(v)` replaces them, like the Python SDK building the
    /// span from `sampling_result.attributes`, so custom samplers can add or remove attributes.
    pub attributes: Option<Vec<(String, Value)>>,
    /// The trace state of the new span context; `None` is the empty state. Built-in samplers
    /// return the parent's.
    pub trace_state: Option<Arc<TraceState>>,
}

/// `Sampler`: decides, at span creation, whether and how a span is recorded.
pub trait Sampler: Send + Sync {
    /// `should_sample`. Runs on the span-start hot path of every thread: keep it cheap.
    fn should_sample(&self, params: &SamplingParams<'_>) -> SamplingResult;

    /// `get_description`, e.g. `AlwaysOnSampler`.
    fn description(&self) -> String;
}

/// `_get_parent_trace_state`: the parent's trace state when the parent is valid.
fn parent_trace_state(parent: Option<&SpanContext>) -> Option<Arc<TraceState>> {
    parent
        .filter(|p| p.is_valid())
        .map(|p| Arc::clone(&p.trace_state))
}

/// The result of the built-in samplers: DROP carries an empty attribute set, the others pass
/// the span's attributes through.
fn result(decision: Decision, params: &SamplingParams<'_>) -> SamplingResult {
    SamplingResult {
        decision,
        attributes: (decision == Decision::Drop).then(Vec::new),
        trace_state: parent_trace_state(params.parent),
    }
}

/// `StaticSampler`: always the same decision (`ALWAYS_ON` / `ALWAYS_OFF`).
pub struct StaticSampler {
    /// The decision returned for every span.
    pub decision: Decision,
}

/// `ALWAYS_ON`.
pub fn always_on() -> Arc<dyn Sampler> {
    Arc::new(StaticSampler {
        decision: Decision::RecordAndSample,
    })
}

/// `ALWAYS_OFF`.
pub fn always_off() -> Arc<dyn Sampler> {
    Arc::new(StaticSampler {
        decision: Decision::Drop,
    })
}

impl Sampler for StaticSampler {
    fn should_sample(&self, params: &SamplingParams<'_>) -> SamplingResult {
        result(self.decision, params)
    }

    fn description(&self) -> String {
        if self.decision == Decision::Drop {
            "AlwaysOffSampler"
        } else {
            "AlwaysOnSampler"
        }
        .to_owned()
    }
}

/// `TraceIdRatioBased(rate)`: samples the given fraction of traces, deterministically from the
/// trace id.
pub struct TraceIdRatioBased {
    rate: f64,
    bound: u128,
}

impl TraceIdRatioBased {
    /// For compatibility with 64 bit trace ids, the sampler only looks at the 64 low-order bits.
    const TRACE_ID_LIMIT: u128 = (1u128 << 64) - 1;
    /// `TRACE_ID_LIMIT + 1` as a float (exactly 2**64).
    const BOUND_SCALE: f64 = 18_446_744_073_709_551_616.0;

    /// Rejects, with the SDK's `ValueError` message, a rate outside `[0.0, 1.0]` and NaN (which
    /// passes the range check in Python but makes `round()` raise).
    pub fn new(rate: f64) -> Result<Self, ConfigError> {
        #[allow(
            clippy::manual_range_contains,
            reason = "NaN must reach `get_bound_for_rate` like in Python, so not `!(0.0..=1.0).contains`"
        )]
        if rate < 0.0 || rate > 1.0 {
            return Err(ConfigError(
                "Probability must be in range [0.0, 1.0].".to_owned(),
            ));
        }
        let bound = Self::get_bound_for_rate(rate)?;
        Ok(TraceIdRatioBased { rate, bound })
    }

    /// `round(rate * (TRACE_ID_LIMIT + 1))`: the product is exact (a power-of-two scaling) and
    /// `round_ties_even` is Python's banker's rounding of `round(float)`.
    pub fn get_bound_for_rate(rate: f64) -> Result<u128, ConfigError> {
        if rate.is_nan() {
            return Err(ConfigError(
                "cannot convert float NaN to integer".to_owned(),
            ));
        }
        if rate.is_infinite() {
            return Err(ConfigError(
                "cannot convert float infinity to integer".to_owned(),
            ));
        }
        // The cast is exact: the rounded value is a whole number in `[0, 2**64]` for any rate
        // that passed `new`'s range check.
        Ok((rate * Self::BOUND_SCALE).round_ties_even() as u128)
    }

    /// A trace is sampled when its 64 low bits are below this bound (`0` ..= `2**64`).
    pub fn bound(&self) -> u128 {
        self.bound
    }
}

impl Sampler for TraceIdRatioBased {
    fn should_sample(&self, params: &SamplingParams<'_>) -> SamplingResult {
        let decision = if (params.trace_id & Self::TRACE_ID_LIMIT) < self.bound {
            Decision::RecordAndSample
        } else {
            Decision::Drop
        };
        result(decision, params)
    }

    fn description(&self) -> String {
        format!("TraceIdRatioBased{{{}}}", py_float_repr(self.rate))
    }
}

/// `ParentBased`: delegates to a sampler chosen by the parent's remoteness and sampled flag.
pub struct ParentBased {
    /// Used when there is no valid parent.
    pub root: Arc<dyn Sampler>,
    /// Used for a sampled remote parent.
    pub remote_parent_sampled: Arc<dyn Sampler>,
    /// Used for an unsampled remote parent.
    pub remote_parent_not_sampled: Arc<dyn Sampler>,
    /// Used for a sampled local parent.
    pub local_parent_sampled: Arc<dyn Sampler>,
    /// Used for an unsampled local parent.
    pub local_parent_not_sampled: Arc<dyn Sampler>,
}

impl ParentBased {
    /// The SDK defaults for everything but the root: sampled parents are kept (ALWAYS_ON),
    /// unsampled ones dropped (ALWAYS_OFF).
    pub fn new(root: Arc<dyn Sampler>) -> Self {
        ParentBased {
            root,
            remote_parent_sampled: always_on(),
            remote_parent_not_sampled: always_off(),
            local_parent_sampled: always_on(),
            local_parent_not_sampled: always_off(),
        }
    }
}

impl Sampler for ParentBased {
    fn should_sample(&self, params: &SamplingParams<'_>) -> SamplingResult {
        let sampler = match params.parent {
            Some(p) if p.is_valid() => match (p.is_remote, p.trace_flags.sampled()) {
                (true, true) => &self.remote_parent_sampled,
                (true, false) => &self.remote_parent_not_sampled,
                (false, true) => &self.local_parent_sampled,
                (false, false) => &self.local_parent_not_sampled,
            },
            _ => &self.root,
        };
        sampler.should_sample(params)
    }

    fn description(&self) -> String {
        format!(
            "ParentBased{{root:{},remoteParentSampled:{},remoteParentNotSampled:{},localParentSampled:{},localParentNotSampled:{}}}",
            self.root.description(),
            self.remote_parent_sampled.description(),
            self.remote_parent_not_sampled.description(),
            self.local_parent_sampled.description(),
            self.local_parent_not_sampled.description(),
        )
    }
}

/// `AlwaysRecordSampler(root)`: the decision of `root`, except that a `Drop` becomes
/// `RecordOnly`; attributes and trace state are those of `root`.
pub struct AlwaysRecordSampler {
    root: Arc<dyn Sampler>,
}

impl AlwaysRecordSampler {
    /// Wraps `root`.
    pub fn new(root: Arc<dyn Sampler>) -> Self {
        AlwaysRecordSampler { root }
    }
}

impl Sampler for AlwaysRecordSampler {
    fn should_sample(&self, params: &SamplingParams<'_>) -> SamplingResult {
        let mut result = self.root.should_sample(params);
        if result.decision == Decision::Drop {
            result.decision = Decision::RecordOnly;
        }
        result
    }

    fn description(&self) -> String {
        format!("AlwaysRecordSampler{{{}}}", self.root.description())
    }
}

/// `DEFAULT_ON` = `ParentBased(ALWAYS_ON)`.
pub fn default_on() -> Arc<dyn Sampler> {
    Arc::new(ParentBased::new(always_on()))
}

/// `DEFAULT_OFF` = `ParentBased(ALWAYS_OFF)`.
pub fn default_off() -> Arc<dyn Sampler> {
    Arc::new(ParentBased::new(always_off()))
}

/// `ParentBasedTraceIdRatio(rate)`: [`TraceIdRatioBased`] for root spans.
pub fn parent_based_traceidratio(rate: f64) -> Result<Arc<dyn Sampler>, ConfigError> {
    Ok(Arc::new(ParentBased::new(Arc::new(
        TraceIdRatioBased::new(rate)?,
    ))))
}

/// Python `float(str)`: surrounding whitespace, optional sign, `inf`/`nan`, `_` between digits.
fn parse_py_float(s: &str) -> Option<f64> {
    let s = s.trim();
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let digit_at = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'_' && (i == 0 || !digit_at(i - 1) || !digit_at(i + 1)) {
            return None;
        }
    }
    s.replace('_', "").parse().ok()
}

/// `float(OTEL_TRACES_SAMPLER_ARG)` handed to `build`. A value that does not parse, or that the
/// sampler rejects, warns and builds the sampler with rate `1.0` instead.
fn ratio_from_env(
    env: EnvLookup<'_>,
    build: fn(TraceIdRatioBased) -> Arc<dyn Sampler>,
) -> Arc<dyn Sampler> {
    let sampler = parse_py_float(&env("OTEL_TRACES_SAMPLER_ARG").unwrap_or_default())
        .and_then(|rate| TraceIdRatioBased::new(rate).ok());
    build(sampler.unwrap_or_else(|| {
        diag::warn(
            LOGGER,
            "Could not convert TRACES_SAMPLER_ARG to float. Using default rate 1.0.",
        );
        TraceIdRatioBased {
            rate: 1.0,
            bound: TraceIdRatioBased::TRACE_ID_LIMIT + 1,
        }
    }))
}

/// `_get_from_env_or_default()` on the process environment.
pub fn from_env_or_default() -> Arc<dyn Sampler> {
    from_env_or_default_with(&process_env)
}

/// `_get_from_env_or_default()` reading `env`: `OTEL_TRACES_SAMPLER` (default
/// `parentbased_always_on`; an unknown name warns and falls back to it) and, for the ratio
/// samplers, `OTEL_TRACES_SAMPLER_ARG`; a rate that is missing, unparsable or outside
/// `[0.0, 1.0]` warns and becomes `1.0`.
pub fn from_env_or_default_with(env: EnvLookup<'_>) -> Arc<dyn Sampler> {
    let name = env("OTEL_TRACES_SAMPLER")
        .unwrap_or_else(|| "parentbased_always_on".to_owned())
        .to_lowercase();
    match name.as_str() {
        "always_on" => always_on(),
        "always_off" => always_off(),
        "parentbased_always_on" => default_on(),
        "parentbased_always_off" => default_off(),
        "traceidratio" => ratio_from_env(env, |sampler| Arc::new(sampler)),
        "parentbased_traceidratio" => {
            ratio_from_env(env, |sampler| Arc::new(ParentBased::new(Arc::new(sampler))))
        }
        _ => {
            diag::warn(LOGGER, &format!("Couldn't recognize sampler {name}."));
            default_on()
        }
    }
}
