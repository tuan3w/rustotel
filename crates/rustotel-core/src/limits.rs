// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Span limits: `SpanLimits` of `sdk/trace/__init__.py`.
//!
//! Each limit comes from an explicit argument, else its `OTEL_*` environment variable, else a
//! default (128 for counts, unbounded for lengths). An environment value that is empty after
//! `strip()` means "no limit". The global `OTEL_ATTRIBUTE_COUNT_LIMIT` and
//! `OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT` only serve as the default of the model-specific ones.

use crate::env::{process_env, py_int, EnvLookup};
use crate::error::ConfigError;

/// Every count limit defaults to 128 in the SDK.
const DEFAULT_COUNT_LIMIT: usize = 128;

const OTEL_ATTRIBUTE_COUNT_LIMIT: &str = "OTEL_ATTRIBUTE_COUNT_LIMIT";
const OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT: &str = "OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT";
const OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT: &str = "OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT";
const OTEL_LINK_ATTRIBUTE_COUNT_LIMIT: &str = "OTEL_LINK_ATTRIBUTE_COUNT_LIMIT";
const OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT: &str = "OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT";
const OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT: &str = "OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT";
const OTEL_SPAN_EVENT_COUNT_LIMIT: &str = "OTEL_SPAN_EVENT_COUNT_LIMIT";
const OTEL_SPAN_LINK_COUNT_LIMIT: &str = "OTEL_SPAN_LINK_COUNT_LIMIT";

/// The resolved limits of a tracer provider; `None` means unbounded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpanLimits {
    /// Events per span.
    pub max_events: Option<usize>,
    /// Links per span.
    pub max_links: Option<usize>,
    /// The global attribute count limit. Only a default for the model-specific limits below;
    /// the SDK never applies it to anything itself.
    pub max_attributes: Option<usize>,
    /// Attributes per span.
    pub max_span_attributes: Option<usize>,
    /// Attributes per event.
    pub max_event_attributes: Option<usize>,
    /// Attributes per link.
    pub max_link_attributes: Option<usize>,
    /// The global attribute value length limit: applies to event and link attributes.
    pub max_attribute_length: Option<usize>,
    /// Attribute value length of span attributes; defaults to `max_attribute_length`.
    pub max_span_attribute_length: Option<usize>,
}

/// An explicit limit argument. Absence (`None` in [`LimitArgs`]) means "read the environment".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// `SpanLimits.UNSET` (`-1`): no limit.
    Unset,
    /// A count or length; a negative value other than the `UNSET` sentinel is the SDK's
    /// `ValueError`.
    Value(i64),
}

impl Limit {
    /// A host integer: `-1` is [`Limit::Unset`].
    pub fn from_int(n: i64) -> Limit {
        if n == -1 {
            Limit::Unset
        } else {
            Limit::Value(n)
        }
    }
}

/// The keyword arguments of `SpanLimits(...)`, each `None` when not passed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LimitArgs {
    /// `max_attributes`.
    pub max_attributes: Option<Limit>,
    /// `max_events`.
    pub max_events: Option<Limit>,
    /// `max_links`.
    pub max_links: Option<Limit>,
    /// `max_span_attributes`.
    pub max_span_attributes: Option<Limit>,
    /// `max_event_attributes`.
    pub max_event_attributes: Option<Limit>,
    /// `max_link_attributes`.
    pub max_link_attributes: Option<Limit>,
    /// `max_attribute_length`.
    pub max_attribute_length: Option<Limit>,
    /// `max_span_attribute_length`.
    pub max_span_attribute_length: Option<Limit>,
}

/// `SpanLimits._from_env_if_absent`: the explicit argument, else the environment variable, else
/// `default`.
fn from_env_if_absent(
    arg: Option<Limit>,
    env_var: &str,
    default: Option<usize>,
    env: EnvLookup<'_>,
) -> Result<Option<usize>, ConfigError> {
    let not_non_negative = |got: &dyn std::fmt::Display| {
        ConfigError(format!(
            "{env_var} must be a non-negative integer but got {got}"
        ))
    };
    let n = match arg {
        Some(Limit::Unset) => return Ok(None),
        Some(Limit::Value(n)) => n,
        None => {
            let Some(raw) = env(env_var) else {
                return Ok(default);
            };
            let text = raw.trim().to_lowercase();
            if text.is_empty() {
                return Ok(None);
            }
            py_int(&text).ok_or_else(|| not_non_negative(&text))?
        }
    };
    if n < 0 {
        return Err(not_non_negative(&n));
    }
    Ok(Some(usize::try_from(n).unwrap_or(usize::MAX)))
}

impl SpanLimits {
    /// `SpanLimits()`: everything from the process environment and the defaults.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::resolve(LimitArgs::default(), &process_env)
    }

    /// `SpanLimits(**args)` reading `env` for every limit not passed explicitly. The error is
    /// the SDK's `ValueError` for a negative or unparsable limit.
    pub fn resolve(args: LimitArgs, env: EnvLookup<'_>) -> Result<Self, ConfigError> {
        let max_events = from_env_if_absent(
            args.max_events,
            OTEL_SPAN_EVENT_COUNT_LIMIT,
            Some(DEFAULT_COUNT_LIMIT),
            env,
        )?;
        let max_links = from_env_if_absent(
            args.max_links,
            OTEL_SPAN_LINK_COUNT_LIMIT,
            Some(DEFAULT_COUNT_LIMIT),
            env,
        )?;

        let global_max_attributes =
            from_env_if_absent(args.max_attributes, OTEL_ATTRIBUTE_COUNT_LIMIT, None, env)?;
        let model_default = Some(global_max_attributes.unwrap_or(DEFAULT_COUNT_LIMIT));
        let max_span_attributes = from_env_if_absent(
            args.max_span_attributes,
            OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT,
            model_default,
            env,
        )?;
        let max_event_attributes = from_env_if_absent(
            args.max_event_attributes,
            OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT,
            model_default,
            env,
        )?;
        let max_link_attributes = from_env_if_absent(
            args.max_link_attributes,
            OTEL_LINK_ATTRIBUTE_COUNT_LIMIT,
            model_default,
            env,
        )?;

        let max_attribute_length = from_env_if_absent(
            args.max_attribute_length,
            OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT,
            None,
            env,
        )?;
        let max_span_attribute_length = from_env_if_absent(
            args.max_span_attribute_length,
            OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT,
            max_attribute_length,
            env,
        )?;

        Ok(SpanLimits {
            max_events,
            max_links,
            max_attributes: Some(global_max_attributes.unwrap_or(DEFAULT_COUNT_LIMIT)),
            max_span_attributes,
            max_event_attributes,
            max_link_attributes,
            max_attribute_length,
            max_span_attribute_length,
        })
    }

    /// `_UnsetLimits`: nothing is limited. `max_attributes` is still 128: an `UNSET` global
    /// limit makes the SDK fall back to the default for that one field.
    pub fn unlimited() -> Self {
        SpanLimits {
            max_events: None,
            max_links: None,
            max_attributes: Some(DEFAULT_COUNT_LIMIT),
            max_span_attributes: None,
            max_event_attributes: None,
            max_link_attributes: None,
            max_attribute_length: None,
            max_span_attribute_length: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_int_syntax() {
        assert_eq!(py_int("12"), Some(12));
        assert_eq!(py_int(" +12 "), Some(12));
        assert_eq!(py_int("-3"), Some(-3));
        assert_eq!(py_int("1_000"), Some(1000));
        assert_eq!(py_int("007"), Some(7));
        assert_eq!(py_int("1__0"), None);
        assert_eq!(py_int("_1"), None);
        assert_eq!(py_int("1_"), None);
        assert_eq!(py_int(""), None);
        assert_eq!(py_int("-"), None);
        assert_eq!(py_int("1.5"), None);
        assert_eq!(py_int("bad"), None);
        // arbitrary-precision in Python, saturated here
        assert_eq!(py_int("99999999999999999999999"), Some(i64::MAX));
    }

    #[test]
    fn env_value_is_stripped_and_empty_means_no_limit() {
        let env = |k: &str| (k == OTEL_SPAN_EVENT_COUNT_LIMIT).then(|| "  17 ".to_owned());
        let l = SpanLimits::resolve(LimitArgs::default(), &env).unwrap();
        assert_eq!(l.max_events, Some(17));
        let env = |k: &str| (k == OTEL_SPAN_EVENT_COUNT_LIMIT).then(|| "   ".to_owned());
        let l = SpanLimits::resolve(LimitArgs::default(), &env).unwrap();
        assert_eq!(l.max_events, None);
    }

    #[test]
    fn explicit_argument_beats_env_and_negative_errors() {
        let env = |_: &str| Some("5".to_owned());
        let l = SpanLimits::resolve(
            LimitArgs {
                max_events: Some(Limit::Value(9)),
                ..LimitArgs::default()
            },
            &env,
        )
        .unwrap();
        assert_eq!(l.max_events, Some(9));
        assert_eq!(l.max_links, Some(5));
        let err = SpanLimits::resolve(
            LimitArgs {
                max_events: Some(Limit::Value(-5)),
                ..LimitArgs::default()
            },
            &env,
        )
        .unwrap_err();
        assert_eq!(
            err.0,
            "OTEL_SPAN_EVENT_COUNT_LIMIT must be a non-negative integer but got -5"
        );
        assert_eq!(Limit::from_int(-1), Limit::Unset);
        assert_eq!(Limit::from_int(3), Limit::Value(3));
    }

    #[test]
    fn global_count_limit_is_the_default_of_the_model_limits() {
        let env = |k: &str| (k == OTEL_ATTRIBUTE_COUNT_LIMIT).then(|| "7".to_owned());
        let l = SpanLimits::resolve(LimitArgs::default(), &env).unwrap();
        assert_eq!(
            (
                l.max_attributes,
                l.max_span_attributes,
                l.max_event_attributes,
                l.max_link_attributes
            ),
            (Some(7), Some(7), Some(7), Some(7))
        );
        // a model-specific env value wins over the global one
        let env = |k: &str| match k {
            OTEL_ATTRIBUTE_COUNT_LIMIT => Some("7".to_owned()),
            OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT => Some("3".to_owned()),
            _ => None,
        };
        let l = SpanLimits::resolve(LimitArgs::default(), &env).unwrap();
        assert_eq!(
            (l.max_span_attributes, l.max_event_attributes),
            (Some(3), Some(7))
        );
    }

    #[test]
    fn unlimited_matches_unset_limits() {
        let l = SpanLimits::unlimited();
        // `_UnsetLimits.max_attributes` is 128 (the SDK only uses the global limit as a default)
        assert_eq!(l.max_attributes, Some(128));
        assert_eq!(
            (
                l.max_events,
                l.max_links,
                l.max_span_attributes,
                l.max_event_attributes,
                l.max_link_attributes
            ),
            (None, None, None, None, None)
        );
        assert_eq!(
            (l.max_attribute_length, l.max_span_attribute_length),
            (None, None)
        );
    }
}
