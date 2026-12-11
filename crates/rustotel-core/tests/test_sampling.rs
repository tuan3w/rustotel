// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Ports of `opentelemetry-sdk/tests/trace/test_sampling.py`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "test code"
)]

#[path = "common/values.rs"]
mod values;

use rustotel_core::limits::{LimitArgs, SpanLimits};
use rustotel_core::sampling::{
    self, AlwaysRecordSampler, Decision, ParentBased, Sampler, SamplingParams, SamplingResult,
    TraceIdRatioBased,
};
use rustotel_core::types::{SpanKind, TraceFlags};
use rustotel_core::{
    InstrumentationScope, Resource, SpanBuilder, SpanContext, StartedSpan, TraceState,
    TracerProvider, Value,
};
use std::sync::Arc;
use values::*;

const TO_DEFAULT: u8 = 0;
const TO_SAMPLED: u8 = 1;

fn parent(flags: u8, is_remote: bool, state: &TraceState) -> SpanContext {
    ctx_with(0xDEADBEEF, 0xDEADBEF0, is_remote, flags, state.clone())
}

fn sample(
    sampler: &dyn Sampler,
    parent: Option<&SpanContext>,
    trace_id: u128,
    name: &str,
    attributes: &[(String, Value)],
) -> SamplingResult {
    sampler.should_sample(&SamplingParams {
        parent,
        trace_id,
        name,
        kind: SpanKind::Internal,
        attributes,
        links: &[],
    })
}

fn expected_attributes(
    result: &SamplingResult,
    passed: &[(String, Value)],
) -> Vec<(String, Value)> {
    // `attributes: None` = the span keeps what was passed to start_span
    result.attributes.clone().unwrap_or_else(|| passed.to_vec())
}

/// Exactly `2^exp` for a normal exponent; `f64::powi` is not required to be exact.
fn pow2(exp: i32) -> f64 {
    let biased = u64::try_from(1023 + exp).expect("normal exponent");
    f64::from_bits(biased << 52)
}

fn state() -> TraceState {
    TraceState::from_entries(&[("key".to_owned(), "value".to_owned())])
}

// ported from test_sampling.py::TestDecision::test_is_recording
#[test]
fn test_is_recording() {
    assert!(Decision::RecordOnly.is_recording());
    assert!(Decision::RecordAndSample.is_recording());
    assert!(!Decision::Drop.is_recording());
}

// ported from test_sampling.py::TestDecision::test_is_sampled
#[test]
fn test_is_sampled() {
    assert!(!Decision::RecordOnly.is_sampled());
    assert!(Decision::RecordAndSample.is_sampled());
    assert!(!Decision::Drop.is_sampled());
}

// ported from test_sampling.py::TestSamplingResult::test_ctr
#[test]
fn test_ctr() {
    // `MappingProxyType` immutability is Rust ownership; the constructor semantics remain
    let trace_state = Arc::new(state());
    let result = SamplingResult {
        decision: Decision::RecordOnly,
        attributes: Some(attrs(&[("asd", s("test"))])),
        trace_state: Some(trace_state.clone()),
    };
    assert_eq!(result.decision, Decision::RecordOnly);
    assert_eq!(result.attributes.as_ref().unwrap().len(), 1);
    assert_eq!(
        result.attributes.as_ref().unwrap()[0],
        ("asd".to_owned(), s("test"))
    );
    assert_eq!(
        result.trace_state.as_ref().unwrap().get("key"),
        Some("value")
    );
}

// ported from test_sampling.py::TestSampler::test_always_on
#[test]
fn test_always_on() {
    let trace_state = state();
    let passed = attrs(&[("sampled.expect", s("true"))]);
    for flags in [Some(TO_DEFAULT), Some(TO_SAMPLED), None] {
        let context = flags.map(|f| parent(f, false, &trace_state));
        let r = sample(
            &*sampling::always_on(),
            context.as_ref(),
            0xDEADBEF1,
            "sampling on",
            &passed,
        );
        assert!(r.decision.is_sampled());
        assert_eq!(expected_attributes(&r, &passed), passed);
        match &context {
            Some(_) => assert_eq!(r.trace_state.as_deref(), Some(&trace_state)),
            None => assert!(r.trace_state.is_none()),
        }
    }
}

// ported from test_sampling.py::TestSampler::test_always_off
#[test]
fn test_always_off() {
    let trace_state = state();
    let passed = attrs(&[("sampled.expect", s("false"))]);
    for flags in [Some(TO_DEFAULT), Some(TO_SAMPLED), None] {
        let context = flags.map(|f| parent(f, false, &trace_state));
        let r = sample(
            &*sampling::always_off(),
            context.as_ref(),
            0xDEADBEF1,
            "sampling off",
            &passed,
        );
        assert!(!r.decision.is_sampled());
        assert_eq!(expected_attributes(&r, &passed), vec![]);
        match &context {
            Some(_) => assert_eq!(r.trace_state.as_deref(), Some(&trace_state)),
            None => assert!(r.trace_state.is_none()),
        }
    }
}

// ported from test_sampling.py::TestSampler::test_default_on
#[test]
fn test_default_on() {
    let trace_state = state();
    let default_on = sampling::default_on();
    let off = attrs(&[("sampled.expect", s("false"))]);
    let on = attrs(&[("sampled.expect", s("true"))]);

    let context = parent(TO_DEFAULT, false, &trace_state);
    let r = sample(
        &*default_on,
        Some(&context),
        0xDEADBEF1,
        "unsampled parent, sampling on",
        &off,
    );
    assert!(!r.decision.is_sampled());
    assert_eq!(expected_attributes(&r, &off), vec![]);
    assert_eq!(r.trace_state.as_deref(), Some(&trace_state));

    let context = parent(TO_SAMPLED, false, &trace_state);
    let r = sample(
        &*default_on,
        Some(&context),
        0xDEADBEF1,
        "sampled parent, sampling on",
        &on,
    );
    assert!(r.decision.is_sampled());
    assert_eq!(expected_attributes(&r, &on), on);
    assert_eq!(r.trace_state.as_deref(), Some(&trace_state));

    let r = sample(
        &*default_on,
        None,
        0xDEADBEF1,
        "no parent, sampling on",
        &on,
    );
    assert!(r.decision.is_sampled());
    assert_eq!(expected_attributes(&r, &on), on);
    assert!(r.trace_state.is_none());
}

// ported from test_sampling.py::TestSampler::test_default_off
#[test]
fn test_default_off() {
    let trace_state = state();
    let default_off = sampling::default_off();
    let off = attrs(&[("sampled.expect", s("false"))]);
    let on = attrs(&[("sampled.expect", s("true"))]);

    let context = parent(TO_DEFAULT, false, &trace_state);
    let r = sample(
        &*default_off,
        Some(&context),
        0xDEADBEF1,
        "unsampled parent, sampling off",
        &off,
    );
    assert!(!r.decision.is_sampled());
    assert_eq!(expected_attributes(&r, &off), vec![]);
    assert_eq!(r.trace_state.as_deref(), Some(&trace_state));

    let context = parent(TO_SAMPLED, false, &trace_state);
    let r = sample(
        &*default_off,
        Some(&context),
        0xDEADBEF1,
        "sampled parent, sampling on",
        &on,
    );
    assert!(r.decision.is_sampled());
    assert_eq!(expected_attributes(&r, &on), on);
    assert_eq!(r.trace_state.as_deref(), Some(&trace_state));

    let r = sample(
        &*default_off,
        None,
        0xDEADBEF1,
        "unsampled parent, sampling off",
        &off,
    );
    assert!(!r.decision.is_sampled());
    assert_eq!(expected_attributes(&r, &off), vec![]);
    assert!(r.trace_state.is_none());
}

// ported from test_sampling.py::TestSampler::test_probability_sampler
#[test]
fn test_probability_sampler() {
    let sampler = TraceIdRatioBased::new(0.5).unwrap();
    // sample based on the trace ID when there is no parent; trace_state is empty (parent based)
    let on = attrs(&[("sampled.expect", s("true"))]);
    let r = sample(&sampler, None, 0x7FFFFFFFFFFFFFFF, "sampled true", &on);
    assert!(r.decision.is_sampled());
    assert_eq!(expected_attributes(&r, &on), on);
    assert!(r.trace_state.is_none());

    let off = attrs(&[("sampled.expect", s("false"))]);
    let r = sample(&sampler, None, 0x8000000000000000, "sampled false", &off);
    assert!(!r.decision.is_sampled());
    assert_eq!(expected_attributes(&r, &off), vec![]);
    assert!(r.trace_state.is_none());
}

// ported from test_sampling.py::TestSampler::test_probability_sampler_zero
#[test]
fn test_probability_sampler_zero() {
    let default_off = TraceIdRatioBased::new(0.0).unwrap();
    assert!(!sample(&default_off, None, 0x0, "span name", &[])
        .decision
        .is_sampled());
}

// ported from test_sampling.py::TestSampler::test_probability_sampler_one
#[test]
fn test_probability_sampler_one() {
    let default_off = TraceIdRatioBased::new(1.0).unwrap();
    assert!(
        sample(&default_off, None, 0xFFFFFFFFFFFFFFFF, "span name", &[])
            .decision
            .is_sampled()
    );
    assert_eq!(default_off.bound(), 1u128 << 64);
}

// ported from test_sampling.py::TestSampler::test_probability_sampler_limits
#[test]
fn test_probability_sampler_limits() {
    // Sample one of every 2^64 (= 5e-20) traces: only trace ID 0x0 is sampled
    let almost_always_off = TraceIdRatioBased::new(pow2(-64)).unwrap();
    assert!(sample(&almost_always_off, None, 0x0, "span name", &[])
        .decision
        .is_sampled());
    assert!(!sample(&almost_always_off, None, 0x1, "span name", &[])
        .decision
        .is_sampled());
    assert_eq!(
        TraceIdRatioBased::get_bound_for_rate(pow2(-64)).unwrap(),
        0x1
    );

    // `1 - 2**-64` is 1.0 in float arithmetic
    let almost_always_on = TraceIdRatioBased::new(1.0 - pow2(-64)).unwrap();
    assert!(sample(
        &almost_always_on,
        None,
        0xFFFFFFFFFFFFFFFE,
        "span name",
        &[]
    )
    .decision
    .is_sampled());

    // the highest effective sampling rate < 1 refuses trace id 0xffffffffffffffff
    let almost_almost_always_on = TraceIdRatioBased::new(1.0 - f64::EPSILON).unwrap();
    assert!(!sample(
        &almost_almost_always_on,
        None,
        0xFFFFFFFFFFFFFFFF,
        "span name",
        &[]
    )
    .decision
    .is_sampled());
    assert!(almost_almost_always_on.bound() < 0xFFFFFFFFFFFFFFFF);
}

// `TraceIdRatioBased(rate)` validation and Python `round()` (banker's rounding) of the bound
#[test]
fn ratio_sampler_validation_and_rounding() {
    assert_eq!(
        TraceIdRatioBased::new(-0.1)
            .err()
            .map(|e| e.to_string())
            .as_deref(),
        Some("Probability must be in range [0.0, 1.0].")
    );
    assert_eq!(
        TraceIdRatioBased::new(1.1)
            .err()
            .map(|e| e.to_string())
            .as_deref(),
        Some("Probability must be in range [0.0, 1.0].")
    );
    // NaN passes the range check in Python and then fails in `round()`
    assert_eq!(
        TraceIdRatioBased::new(f64::NAN)
            .err()
            .map(|e| e.to_string())
            .as_deref(),
        Some("cannot convert float NaN to integer")
    );
    // 0.5 * 2**64 = 2**63 exactly
    assert_eq!(TraceIdRatioBased::new(0.5).unwrap().bound(), 1u128 << 63);
    // exact halves round to even: 2**-65 * 2**64 = 0.5 -> 0, 3 * 2**-65 -> 1.5 -> 2, 5 * 2**-65 -> 2.5 -> 2
    let unit = pow2(-65);
    assert_eq!(TraceIdRatioBased::get_bound_for_rate(unit).unwrap(), 0);
    assert_eq!(
        TraceIdRatioBased::get_bound_for_rate(3.0 * unit).unwrap(),
        2
    );
    assert_eq!(
        TraceIdRatioBased::get_bound_for_rate(5.0 * unit).unwrap(),
        2
    );
    assert_eq!(
        TraceIdRatioBased::get_bound_for_rate(7.0 * unit).unwrap(),
        4
    );
    // 0.25 -> 2**62
    assert_eq!(TraceIdRatioBased::new(0.25).unwrap().bound(), 1u128 << 62);
    // 0.1 * 2**64 = 1844674407370955161.6 -> in f64 it is exactly representable as 1844674407370955264
    assert_eq!(
        TraceIdRatioBased::new(0.1).unwrap().bound(),
        1844674407370955264
    );
}

// the 64 LOW bits of the trace id decide (not the whole id)
#[test]
fn ratio_sampler_uses_the_low_64_bits() {
    let sampler = TraceIdRatioBased::new(0.5).unwrap();
    let high = 0xFFFF_FFFF_FFFF_FFFFu128 << 64;
    assert!(
        sample(&sampler, None, high | 0x7FFF_FFFF_FFFF_FFFF, "n", &[])
            .decision
            .is_sampled()
    );
    assert!(
        !sample(&sampler, None, high | 0x8000_0000_0000_0000, "n", &[])
            .decision
            .is_sampled()
    );
}

#[test]
fn descriptions_match_the_sdk() {
    assert_eq!(sampling::always_on().description(), "AlwaysOnSampler");
    assert_eq!(sampling::always_off().description(), "AlwaysOffSampler");
    assert_eq!(
        TraceIdRatioBased::new(0.5).unwrap().description(),
        "TraceIdRatioBased{0.5}"
    );
    assert_eq!(
        TraceIdRatioBased::new(1.0).unwrap().description(),
        "TraceIdRatioBased{1.0}"
    );
    assert_eq!(
        TraceIdRatioBased::new(0.0).unwrap().description(),
        "TraceIdRatioBased{0.0}"
    );
    assert_eq!(
        TraceIdRatioBased::new(0.001).unwrap().description(),
        "TraceIdRatioBased{0.001}"
    );
    // Python float repr: exponent form below 1e-4
    assert_eq!(
        TraceIdRatioBased::new(0.00001).unwrap().description(),
        "TraceIdRatioBased{1e-05}"
    );
    assert_eq!(
        TraceIdRatioBased::new(1.5e-7).unwrap().description(),
        "TraceIdRatioBased{1.5e-07}"
    );
    assert_eq!(
        sampling::default_off().description(),
        "ParentBased{root:AlwaysOffSampler,remoteParentSampled:AlwaysOnSampler,remoteParentNotSampled:AlwaysOffSampler,localParentSampled:AlwaysOnSampler,localParentNotSampled:AlwaysOffSampler}"
    );
    assert_eq!(
        sampling::parent_based_traceidratio(0.25).unwrap().description(),
        "ParentBased{root:TraceIdRatioBased{0.25},remoteParentSampled:AlwaysOnSampler,remoteParentNotSampled:AlwaysOffSampler,localParentSampled:AlwaysOnSampler,localParentNotSampled:AlwaysOffSampler}"
    );
}

// ported from test_sampling.py::TestSampler::exec_parent_based (via test_parent_based_explicit_parent_context
// and test_parent_based_implicit_parent_context: the sampler receives the already extracted parent span context)
#[test]
fn test_parent_based_explicit_parent_context() {
    let trace_state = state();
    let off = attrs(&[("sampled", s("false"))]);
    let on = attrs(&[("sampled", s("true"))]);
    let check = |sampler: &ParentBased,
                 p: Option<&SpanContext>,
                 trace_id: u128,
                 passed: &[(String, Value)],
                 sampled: bool,
                 expect_state: bool| {
        let r = sample(sampler, p, trace_id, "n", passed);
        assert_eq!(r.decision.is_sampled(), sampled);
        if sampled {
            assert_eq!(expected_attributes(&r, passed), passed);
        } else {
            assert_eq!(expected_attributes(&r, passed), vec![]);
        }
        if expect_state {
            assert_eq!(r.trace_state.as_deref(), Some(&trace_state));
        } else {
            assert!(r.trace_state.is_none());
        }
    };
    let local_unsampled = parent(TO_DEFAULT, false, &trace_state);
    let local_sampled = parent(TO_SAMPLED, false, &trace_state);
    let remote_unsampled = parent(TO_DEFAULT, true, &trace_state);
    let remote_sampled = parent(TO_SAMPLED, true, &trace_state);

    // local, not sampled
    check(
        &ParentBased::new(sampling::always_on()),
        Some(&local_unsampled),
        0x7FFFFFFFFFFFFFFF,
        &off,
        false,
        true,
    );
    // local, not sampled -> opposite sampler
    let mut sampler = ParentBased::new(sampling::always_off());
    sampler.local_parent_not_sampled = sampling::always_on();
    check(
        &sampler,
        Some(&local_unsampled),
        0x7FFFFFFFFFFFFFFF,
        &off,
        true,
        true,
    );
    // local, sampled
    check(
        &ParentBased::new(sampling::always_off()),
        Some(&local_sampled),
        0x8000000000000000,
        &on,
        true,
        true,
    );
    // local, sampled -> opposite sampler
    let mut sampler = ParentBased::new(sampling::always_on());
    sampler.local_parent_sampled = sampling::always_off();
    check(
        &sampler,
        Some(&local_sampled),
        0x7FFFFFFFFFFFFFFF,
        &off,
        false,
        true,
    );
    // remote, not sampled
    check(
        &ParentBased::new(sampling::always_on()),
        Some(&remote_unsampled),
        0x7FFFFFFFFFFFFFFF,
        &off,
        false,
        true,
    );
    // remote, not sampled -> opposite sampler
    let mut sampler = ParentBased::new(sampling::always_off());
    sampler.remote_parent_not_sampled = sampling::always_on();
    check(
        &sampler,
        Some(&remote_unsampled),
        0x7FFFFFFFFFFFFFFF,
        &off,
        true,
        true,
    );
    // remote, sampled
    check(
        &ParentBased::new(sampling::always_off()),
        Some(&remote_sampled),
        0x8000000000000000,
        &on,
        true,
        true,
    );
    // remote, sampled -> opposite sampler
    let mut sampler = ParentBased::new(sampling::always_on());
    sampler.remote_parent_sampled = sampling::always_off();
    check(
        &sampler,
        Some(&remote_sampled),
        0x7FFFFFFFFFFFFFFF,
        &off,
        false,
        true,
    );
    // root span (INVALID_SPAN context) follows the root sampler
    let invalid = SpanContext::invalid();
    check(
        &ParentBased::new(sampling::always_off()),
        Some(&invalid),
        0x8000000000000000,
        &off,
        false,
        false,
    );
    check(
        &ParentBased::new(sampling::always_on()),
        Some(&invalid),
        0x8000000000000000,
        &on,
        true,
        false,
    );
    check(
        &ParentBased::new(sampling::always_on()),
        None,
        0x8000000000000000,
        &on,
        true,
        false,
    );
}

/// `Tracer::start_span` with `parent` as the span's parent: the sampler is reached through the
/// tracer, which must pass it the parent's flags, remote bit and trace state.
fn start_under(sampler: Arc<dyn Sampler>, parent: &SpanContext) -> StartedSpan {
    let provider = TracerProvider::builder()
        .sampler(sampler)
        .span_limits(SpanLimits::resolve(LimitArgs::default(), &|_| None).unwrap())
        .resource(Resource::empty())
        .build()
        .unwrap();
    let mut builder = SpanBuilder::new("child");
    builder.parent = Some(parent);
    provider
        .tracer(InstrumentationScope::new("test_sampling", None, None))
        .start_span(builder)
}

// ported from test_sampling.py::TestSampler::test_parent_based_implicit_parent_context
//
// Python attaches the parent to the current context and the tracer resolves it from there;
// the core has no ambient context, its equivalent of that resolution is `SpanBuilder::parent`.
// `test_parent_based_explicit_parent_context` calls the sampler with the parent directly: this
// one drives the same decisions through `Tracer::start_span`.
#[test]
fn test_parent_based_implicit_parent_context() {
    let trace_state = state();
    for (is_remote, parent_sampled) in [(false, false), (false, true), (true, false), (true, true)]
    {
        let flags = if parent_sampled {
            TO_SAMPLED
        } else {
            TO_DEFAULT
        };
        let parent_context = parent(flags, is_remote, &trace_state);
        let mut opposite = ParentBased::new(sampling::always_on());
        let slot = match (is_remote, parent_sampled) {
            (true, true) => &mut opposite.remote_parent_sampled,
            (true, false) => &mut opposite.remote_parent_not_sampled,
            (false, true) => &mut opposite.local_parent_sampled,
            (false, false) => &mut opposite.local_parent_not_sampled,
        };
        *slot = sampling::always_off();
        // the parent's own decision is followed by default; the overridden slot flips it
        for (sampler, expect_sampled) in [
            (sampling::default_on(), parent_sampled),
            (Arc::new(opposite) as Arc<dyn Sampler>, false),
        ] {
            let label = format!("remote={is_remote} parent_sampled={parent_sampled}");
            match start_under(sampler, &parent_context) {
                StartedSpan::Recording(span) => {
                    assert!(expect_sampled, "{label}: expected a dropped span");
                    let context = span.span_context();
                    assert!(context.trace_flags.sampled(), "{label}");
                    assert_eq!(context.trace_id, parent_context.trace_id, "{label}");
                    assert_eq!(*context.trace_state, trace_state, "{label}");
                }
                StartedSpan::NonRecording(context) => {
                    assert!(!expect_sampled, "{label}: expected a sampled span");
                    assert!(!context.trace_flags.sampled(), "{label}");
                    assert_eq!(context.trace_id, parent_context.trace_id, "{label}");
                }
            }
        }
    }
}

fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |k| {
        pairs
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| (*v).to_owned())
    }
}

fn desc(pairs: &[(&str, &str)]) -> (String, Vec<rustotel_core::diag::Record>) {
    let (sampler, logs) =
        rustotel_core::diag::capture(|| sampling::from_env_or_default_with(&env(pairs)));
    (sampler.description(), logs)
}

#[test]
fn env_default_is_parentbased_always_on_and_silent() {
    let (d, logs) = desc(&[]);
    assert_eq!(d, sampling::default_on().description());
    assert!(logs.is_empty());
}

#[test]
fn env_known_samplers_are_case_insensitive() {
    assert_eq!(
        desc(&[("OTEL_TRACES_SAMPLER", "ALWAYS_OFF")]).0,
        "AlwaysOffSampler"
    );
    assert_eq!(
        desc(&[("OTEL_TRACES_SAMPLER", "always_on")]).0,
        "AlwaysOnSampler"
    );
    assert_eq!(
        desc(&[("OTEL_TRACES_SAMPLER", "parentbased_always_off")]).0,
        sampling::default_off().description()
    );
    assert_eq!(
        desc(&[("OTEL_TRACES_SAMPLER", "parentbased_always_on")]).0,
        sampling::default_on().description()
    );
}

#[test]
fn env_unknown_sampler_warns_and_falls_back() {
    let (d, logs) = desc(&[("OTEL_TRACES_SAMPLER", "Bogus_Sampler")]);
    assert_eq!(d, sampling::default_on().description());
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].logger, "opentelemetry.sdk.trace.sampling");
    assert_eq!(logs[0].message, "Couldn't recognize sampler bogus_sampler.");
}

#[test]
fn env_ratio_samplers() {
    let (d, logs) = desc(&[
        ("OTEL_TRACES_SAMPLER", "traceidratio"),
        ("OTEL_TRACES_SAMPLER_ARG", "0.5"),
    ]);
    assert_eq!(d, "TraceIdRatioBased{0.5}");
    assert!(logs.is_empty());
    let (d, _) = desc(&[
        ("OTEL_TRACES_SAMPLER", "parentbased_traceidratio"),
        ("OTEL_TRACES_SAMPLER_ARG", " 0.25 "),
    ]);
    assert!(d.starts_with("ParentBased{root:TraceIdRatioBased{0.25},"));
    // unparsable, missing or out-of-range argument: warning and rate 1.0
    for pairs in [
        &[
            ("OTEL_TRACES_SAMPLER", "traceidratio"),
            ("OTEL_TRACES_SAMPLER_ARG", "abc"),
        ][..],
        &[("OTEL_TRACES_SAMPLER", "traceidratio")][..],
        &[
            ("OTEL_TRACES_SAMPLER", "traceidratio"),
            ("OTEL_TRACES_SAMPLER_ARG", ""),
        ][..],
    ] {
        let (d, logs) = desc(pairs);
        assert_eq!(d, "TraceIdRatioBased{1.0}");
        assert_eq!(logs.len(), 1);
        assert_eq!(
            logs[0].message,
            "Could not convert TRACES_SAMPLER_ARG to float. Using default rate 1.0."
        );
    }
}

fn ratio_arg(arg: &str) -> (String, Vec<rustotel_core::diag::Record>) {
    desc(&[
        ("OTEL_TRACES_SAMPLER", "traceidratio"),
        ("OTEL_TRACES_SAMPLER_ARG", arg),
    ])
}

fn assert_fallback_rate(arg: &str) {
    let (d, logs) = ratio_arg(arg);
    assert_eq!(d, "TraceIdRatioBased{1.0}", "{arg:?}");
    assert_eq!(logs.len(), 1, "{arg:?}");
    assert_eq!(
        logs[0].message,
        "Could not convert TRACES_SAMPLER_ARG to float. Using default rate 1.0."
    );
}

// ported from test_trace.py::TestTracerSampling::test_ratio_sampler_with_out_of_range_env_arg_does_not_raise
#[test]
fn test_ratio_sampler_with_out_of_range_env_arg_does_not_raise() {
    assert_fallback_rate("5.0");
    assert_fallback_rate("2");
    let (d, logs) = desc(&[
        ("OTEL_TRACES_SAMPLER", "parentbased_traceidratio"),
        ("OTEL_TRACES_SAMPLER_ARG", "5"),
    ]);
    assert!(d.starts_with("ParentBased{root:TraceIdRatioBased{1.0},"));
    assert_eq!(logs.len(), 1);
}

// ported from test_trace.py::TestTracerSampling::test_ratio_sampler_with_negative_env_arg_does_not_raise
#[test]
fn test_ratio_sampler_with_negative_env_arg_does_not_raise() {
    assert_fallback_rate("-0.5");
    assert_fallback_rate("-1");
}

// ported from test_trace.py::TestTracerSampling::test_ratio_sampler_with_env_arg_lower_boundary
#[test]
fn test_ratio_sampler_with_env_arg_lower_boundary() {
    let (d, logs) = ratio_arg("0.0");
    assert_eq!(d, "TraceIdRatioBased{0.0}");
    assert!(logs.is_empty());
}

// ported from test_trace.py::TestTracerSampling::test_ratio_sampler_with_env_arg_upper_boundary
#[test]
fn test_ratio_sampler_with_env_arg_upper_boundary() {
    let (d, logs) = ratio_arg("1.0");
    assert_eq!(d, "TraceIdRatioBased{1.0}");
    assert!(logs.is_empty());
}

// `float(OTEL_TRACES_SAMPLER_ARG)`: only values whose parsed result differs from the `1.0` fallback
// can tell a parse from a fallback, so each case also asserts that no warning was logged
#[test]
fn env_ratio_arg_accepts_python_float_syntax() {
    for (arg, expected) in [
        ("0.2_5", "TraceIdRatioBased{0.25}"),
        ("2_5e-2", "TraceIdRatioBased{0.25}"),
        ("1_0e-2", "TraceIdRatioBased{0.1}"),
        ("+0.5", "TraceIdRatioBased{0.5}"),
        ("5E-1", "TraceIdRatioBased{0.5}"),
        (" .5\n", "TraceIdRatioBased{0.5}"),
        ("5.e-1", "TraceIdRatioBased{0.5}"),
        // exactly 1.0 after parsing, still without the fallback warning
        ("1_0e-1", "TraceIdRatioBased{1.0}"),
    ] {
        let (d, logs) = ratio_arg(arg);
        assert_eq!(d, expected, "{arg:?}");
        assert!(logs.is_empty(), "{arg:?} must parse without a warning");
    }
}

#[test]
fn env_ratio_arg_rejects_non_python_float_syntax_with_a_warning() {
    for arg in [
        "_1", "1_", "1__0", "1_.5", "1._5", "1e_5", "0x10", "1,5", "1e", "--1",
    ] {
        let (d, logs) = ratio_arg(arg);
        assert_eq!(d, "TraceIdRatioBased{1.0}", "{arg:?}");
        assert_eq!(logs.len(), 1, "{arg:?}");
        assert_eq!(
            logs[0].message,
            "Could not convert TRACES_SAMPLER_ARG to float. Using default rate 1.0.",
            "{arg:?}"
        );
    }
}

// `float("inf")` / `float("nan")` parse, are rejected by the sampler and take the fallback
#[test]
fn env_ratio_arg_inf_and_nan_take_the_fallback() {
    for arg in ["inf", "-Infinity", "nan"] {
        let (d, logs) = ratio_arg(arg);
        assert_eq!(d, "TraceIdRatioBased{1.0}", "{arg:?}");
        assert_eq!(logs.len(), 1, "{arg:?}");
        assert_eq!(
            logs[0].message,
            "Could not convert TRACES_SAMPLER_ARG to float. Using default rate 1.0."
        );
    }
}

#[test]
fn trace_flags_constants_used_by_samplers() {
    assert_eq!(TraceFlags::SAMPLED.0, 1);
}

struct Fixed(SamplingResult);

impl Sampler for Fixed {
    fn should_sample(&self, _: &SamplingParams<'_>) -> SamplingResult {
        self.0.clone()
    }

    fn description(&self) -> String {
        "AlwaysOffSampler".to_owned()
    }
}

fn always_record_result(root: Decision) -> (SamplingResult, SamplingResult) {
    let name = format!("{root:?}");
    let root_result = SamplingResult {
        decision: root,
        attributes: Some(attrs(&[("key", s(&name))])),
        trace_state: Some(Arc::new(TraceState::from_entries(&[(
            "key".to_owned(),
            name,
        )]))),
    };
    let sampler = AlwaysRecordSampler::new(Arc::new(Fixed(root_result.clone())));
    let passed = attrs(&[("key", s("passed"))]);
    let actual = sample(&sampler, None, 0, "name", &passed);
    (root_result, actual)
}

fn validate_should_sample(root: Decision, expected: Decision) {
    let (root_result, actual) = always_record_result(root);
    assert_eq!(actual.decision, expected);
    assert_eq!(actual.attributes, root_result.attributes);
    assert_eq!(actual.trace_state, root_result.trace_state);
}

// ported from test_sampling.py::TestAlwaysRecordSampler::test_get_description
#[test]
fn test_always_record_sampler_get_description() {
    let sampler = AlwaysRecordSampler::new(sampling::always_off());
    assert_eq!(
        sampler.description(),
        "AlwaysRecordSampler{AlwaysOffSampler}"
    );
}

// ported from test_sampling.py::TestAlwaysRecordSampler::test_record_and_sample_sampling_decision
#[test]
fn test_always_record_sampler_record_and_sample_sampling_decision() {
    validate_should_sample(Decision::RecordAndSample, Decision::RecordAndSample);
}

// ported from test_sampling.py::TestAlwaysRecordSampler::test_record_only_sampling_decision
#[test]
fn test_always_record_sampler_record_only_sampling_decision() {
    validate_should_sample(Decision::RecordOnly, Decision::RecordOnly);
}

// ported from test_sampling.py::TestAlwaysRecordSampler::test_drop_sampling_decision
#[test]
fn test_always_record_sampler_drop_sampling_decision() {
    validate_should_sample(Decision::Drop, Decision::RecordOnly);
}
