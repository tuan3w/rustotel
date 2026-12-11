// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `_OTLPHTTPClient.export` and `_submit` of `opentelemetry-exporter-otlp-common`
//! (`http.py`, opentelemetry-python 1.45.3): deadline, exponential backoff with jitter,
//! `Retry-After`, retryable statuses, the immediate repeat after a connection error and
//! shutdown.

use super::backoff::{Jitter, MAX_RETRYS};
use super::deadline_from;
use super::http::{HttpError, Post, Response, Transport};
use super::retry_after::extract_retry_after;
use super::shutdown::ShutdownSignal;
use rustotel_core::diag;
use rustotel_core::ExportResult;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LOGGER: &str = "opentelemetry.exporter.otlp.proto.http.trace_exporter";

/// `_RETRYABLE_STATUS_CODES`: 429, 502, 503 and 504.
fn is_retryable(status: u16) -> bool {
    matches!(status, 429 | 502 | 503 | 504)
}

/// `deadline - time.time()` in seconds, negative once the deadline has passed.
fn seconds_until(deadline: Instant, now: Instant) -> f64 {
    if deadline >= now {
        deadline.duration_since(now).as_secs_f64()
    } else {
        -now.duration_since(deadline).as_secs_f64()
    }
}

/// The time sources and the interruptible sleep of the retry loop (`time.time()`,
/// `threading.Event.wait`).
pub(super) trait Clock {
    fn now(&self) -> Instant;

    /// Seconds since the Unix epoch, which an HTTP-date `Retry-After` is relative to.
    fn unix_time(&self) -> f64;

    /// `Event.wait(timeout)`: sleeps until `shutdown` is set or `timeout` passes; returns
    /// whether it is set.
    fn wait(&self, shutdown: &ShutdownSignal, timeout: Duration) -> bool;
}

pub(super) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn unix_time(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64())
    }

    fn wait(&self, shutdown: &ShutdownSignal, timeout: Duration) -> bool {
        shutdown.wait(timeout)
    }
}

/// Delivers a request body with the retry policy of `_OTLPHTTPClient`.
pub(super) struct Sender<T = Transport, C = SystemClock> {
    transport: T,
    clock: C,
    shutdown: Arc<ShutdownSignal>,
    jitter: Jitter,
}

impl Sender {
    pub(super) fn new(transport: Transport, shutdown: Arc<ShutdownSignal>) -> Self {
        Sender::with(transport, SystemClock, shutdown, Jitter::new())
    }
}

impl<T: Post, C: Clock> Sender<T, C> {
    fn with(transport: T, clock: C, shutdown: Arc<ShutdownSignal>, jitter: Jitter) -> Self {
        Sender {
            transport,
            clock,
            shutdown,
            jitter,
        }
    }

    pub(super) fn disconnect(&mut self) {
        self.transport.disconnect();
    }

    pub(super) fn reseed(&mut self) {
        self.jitter.reseed();
    }

    /// `_submit`: one POST with what is left of the deadline and, after a connection error that
    /// left time, one immediate repeat with the remainder.
    fn submit(&mut self, body: &[u8], deadline: Instant) -> Result<Response, HttpError> {
        let timeout = deadline.saturating_duration_since(self.clock.now());
        match self.transport.post(body, timeout) {
            Err(error) if error.kind.is_connection_error() => {
                let now = self.clock.now();
                if deadline > now {
                    self.transport.post(body, deadline.duration_since(now))
                } else {
                    Err(error)
                }
            }
            other => other,
        }
    }

    /// Sends `body` within `timeout` in total: up to [`MAX_RETRYS`] attempts separated by
    /// `2**n * uniform(1 - jitter, 1 + jitter)` seconds or the `Retry-After` of the response,
    /// giving up when the wait would overrun the deadline, on a status that is not retryable and
    /// on shutdown.
    pub(super) fn send(&mut self, body: &[u8], timeout: Duration) -> ExportResult {
        let deadline = deadline_from(self.clock.now(), timeout);
        for retry in 0..MAX_RETRYS {
            let mut backoff = self.jitter.backoff(retry).as_secs_f64();
            let (status, detail, retryable) = match self.submit(body, deadline) {
                Ok(response) if (200..400).contains(&response.status) => {
                    return ExportResult::Success;
                }
                Ok(response) => {
                    let retryable = is_retryable(response.status);
                    if retryable {
                        let unix_now = self.clock.unix_time();
                        if let Some(after) = response
                            .retry_after
                            .as_deref()
                            .and_then(|header| extract_retry_after(header, unix_now))
                        {
                            backoff = after;
                        }
                    }
                    let reason = Some(response.reason).filter(|reason| !reason.is_empty());
                    (Some(response.status), reason, retryable)
                }
                Err(error) => (None, Some(error.message), error.kind.is_connection_error()),
            };

            if !retryable {
                let code = status.map_or_else(|| "None".to_owned(), |status| status.to_string());
                diag::error(
                    LOGGER,
                    &format!(
                        "Failed to export spans batch code: {code}, reason: {}",
                        detail.as_deref().unwrap_or("unknown")
                    ),
                );
                return ExportResult::Failure;
            }
            if retry + 1 == MAX_RETRYS
                || backoff > seconds_until(deadline, self.clock.now())
                || self.shutdown.is_set()
            {
                diag::error(
                    LOGGER,
                    "Failed to export spans batch due to timeout, max retries or shutdown.",
                );
                return ExportResult::Failure;
            }
            diag::warn(
                LOGGER,
                &format!(
                    "Transient error {} encountered while exporting spans batch, retrying in {backoff:.2}s.",
                    detail.as_deref().unwrap_or("None")
                ),
            );
            if self
                .clock
                .wait(&self.shutdown, Duration::from_secs_f64(backoff))
            {
                diag::warn(LOGGER, "Shutdown in progress, aborting retry.");
                break;
            }
        }
        ExportResult::Failure
    }
}

#[cfg(test)]
mod tests;
