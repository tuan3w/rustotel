// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The parameters of `BatchSpanProcessor` (`sdk/trace/export/__init__.py:143-221`): defaults,
//! `OTEL_BSP_*` parsing and `_validate_arguments`.

use crate::diag;
use crate::env::{process_env, py_int};
use crate::error::ConfigError;
use crate::processor::EXPORT_LOGGER;
use std::time::Duration;

/// Delay between two timed exports, in milliseconds.
pub const OTEL_BSP_SCHEDULE_DELAY: &str = "OTEL_BSP_SCHEDULE_DELAY";
/// Accepted and validated like Python, but unused (see [`BatchConfig::export_timeout`]).
pub const OTEL_BSP_EXPORT_TIMEOUT: &str = "OTEL_BSP_EXPORT_TIMEOUT";
/// Capacity of the span queue.
pub const OTEL_BSP_MAX_QUEUE_SIZE: &str = "OTEL_BSP_MAX_QUEUE_SIZE";
/// Largest number of spans per `export` call.
pub const OTEL_BSP_MAX_EXPORT_BATCH_SIZE: &str = "OTEL_BSP_MAX_EXPORT_BATCH_SIZE";

const DEFAULT_MAX_QUEUE_SIZE: i64 = 2048;
const DEFAULT_SCHEDULE_DELAY_MILLIS: i64 = 5000;
const DEFAULT_MAX_EXPORT_BATCH_SIZE: i64 = 512;
const DEFAULT_EXPORT_TIMEOUT_MILLIS: i64 = 30000;

/// Parameters of a [`BatchSpanProcessor`](super::BatchSpanProcessor). Build one with
/// [`Default`], [`from_env`](Self::from_env) or [`from_millis`](Self::from_millis); a hand-built
/// value is checked by [`validate`](Self::validate) when the processor is created.
#[derive(Clone, Debug, PartialEq)]
pub struct BatchConfig {
    /// `max_queue_size`: spans held before the oldest is dropped. Positive.
    pub max_queue_size: usize,
    /// `schedule_delay_millis`: longest wait between two exports. Positive.
    pub schedule_delay: Duration,
    /// `max_export_batch_size`: spans per `export` call; also the queue length that wakes the
    /// worker early. Positive and at most `max_queue_size`.
    pub max_export_batch_size: usize,
    /// `export_timeout_millis`. Kept for parity: like in Python ("Not used. No way currently to
    /// pass timeout to export") nothing reads it.
    pub export_timeout: Duration,
}

impl Default for BatchConfig {
    fn default() -> Self {
        BatchConfig {
            max_queue_size: to_usize(DEFAULT_MAX_QUEUE_SIZE),
            schedule_delay: to_millis(DEFAULT_SCHEDULE_DELAY_MILLIS),
            max_export_batch_size: to_usize(DEFAULT_MAX_EXPORT_BATCH_SIZE),
            export_timeout: to_millis(DEFAULT_EXPORT_TIMEOUT_MILLIS),
        }
    }
}

/// A signed Python `int` as a size: negative values become 0 (rejected by validation).
fn to_usize(value: i64) -> usize {
    usize::try_from(value.max(0)).unwrap_or(usize::MAX)
}

/// A signed Python `int` of milliseconds: negative values become zero.
fn to_millis(value: i64) -> Duration {
    Duration::from_millis(u64::try_from(value).unwrap_or(0))
}

/// The integer in environment variable `name`; an unset variable gives `default`, an
/// unparsable one logs an error and gives `default`.
fn env_int(name: &str, default: i64) -> i64 {
    let Some(text) = process_env(name) else {
        return default;
    };
    py_int(&text).unwrap_or_else(|| {
        diag::error(
            EXPORT_LOGGER,
            &format!("Unable to parse value for {name} as integer. Defaulting to {default}."),
        );
        default
    })
}

fn invalid(message: &str) -> ConfigError {
    ConfigError(message.to_owned())
}

impl BatchConfig {
    /// `OTEL_BSP_*` with the SDK's validation: the `ValueError` of
    /// `BatchSpanProcessor._validate_arguments` is the `Err`. Unparsable values log an error and
    /// fall back to the default.
    pub fn from_env() -> Result<Self, ConfigError> {
        BatchConfig::from_millis(
            env_int(OTEL_BSP_MAX_QUEUE_SIZE, DEFAULT_MAX_QUEUE_SIZE),
            env_int(OTEL_BSP_SCHEDULE_DELAY, DEFAULT_SCHEDULE_DELAY_MILLIS),
            env_int(
                OTEL_BSP_MAX_EXPORT_BATCH_SIZE,
                DEFAULT_MAX_EXPORT_BATCH_SIZE,
            ),
            env_int(OTEL_BSP_EXPORT_TIMEOUT, DEFAULT_EXPORT_TIMEOUT_MILLIS),
        )
    }

    /// The constructor arguments of `BatchSpanProcessor` (signed, like Python ints), validated
    /// by `_validate_arguments`. A negative `export_timeout_millis` is accepted and read as 0.
    pub fn from_millis(
        max_queue_size: i64,
        schedule_delay_millis: i64,
        max_export_batch_size: i64,
        export_timeout_millis: i64,
    ) -> Result<Self, ConfigError> {
        let config = BatchConfig {
            max_queue_size: to_usize(max_queue_size),
            schedule_delay: to_millis(schedule_delay_millis),
            max_export_batch_size: to_usize(max_export_batch_size),
            export_timeout: to_millis(export_timeout_millis),
        };
        config.validate()?;
        Ok(config)
    }

    /// `_validate_arguments`, with the messages of Python's `ValueError`s and in its order.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.max_queue_size == 0 {
            return Err(invalid("max_queue_size must be a positive integer."));
        }
        if self.schedule_delay.is_zero() {
            return Err(invalid("schedule_delay_millis must be positive."));
        }
        if self.max_export_batch_size == 0 {
            return Err(invalid("max_export_batch_size must be a positive integer."));
        }
        if self.max_export_batch_size > self.max_queue_size {
            return Err(invalid(
                "max_export_batch_size must be less than or equal to max_queue_size.",
            ));
        }
        Ok(())
    }
}
