// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! OTLP/gRPC span exporter.
//!
//! Ports `OTLPExporterMixin._export` (`exporter/otlp/proto/grpc/exporter.py`) and `shutdown` of
//! opentelemetry-python 1.45.3: the deadline, the retry loop with jitter, the `RetryInfo` delay,
//! the retryable code set, the channel reset on the first `UNAVAILABLE`, the logger's duplicate
//! filter and the shutdown latch. The channel is [`Channel`]; deviations are tabulated in
//! `porting/otlp.md`.

use super::client::{request_headers, Channel};
use super::config::GrpcConfig;
use super::status::{Code, CodeSet};
use crate::config::{Compression, ConfigError};
use crate::encode::encode_export_request;
use crate::exporter::{
    deadline_after, Jitter, ShutdownHandle, ShutdownSignal, MAX_RETRYS, USER_AGENT,
};
use crate::gzip::Gzip;
use rustotel_core::diag::{self, Level};
use rustotel_core::export::{CancelHandle, ExporterFactory};
use rustotel_core::{ExportResult, SpanData, SpanExporter};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LOGGER: &str = "opentelemetry.exporter.otlp.proto.grpc.exporter";
/// The compressed-flag octet and the 4-octet big-endian length that precede a message.
const PREFIX_LEN: usize = 5;

/// Fills the prefix of `message` (its first [`PREFIX_LEN`] octets) for the payload after it.
/// `None` when the payload does not fit the 32-bit length.
fn write_prefix(message: &mut [u8], compressed: bool) -> Option<()> {
    let len = u32::try_from(message.len() - PREFIX_LEN).ok()?;
    message[0] = u8::from(compressed);
    message[1..PREFIX_LEN].copy_from_slice(&len.to_be_bytes());
    Some(())
}

/// `DuplicateFilter` of `opentelemetry.sdk._shared_internal`, which the stock exporter attaches
/// to its logger: a record with the level and message template of the previous one, in the same
/// 20 second window, is dropped. The stock filter is shared by every exporter of the process;
/// here each exporter has its own.
#[derive(Default)]
struct DuplicateFilter {
    last: Option<(Level, &'static str, u64)>,
}

impl DuplicateFilter {
    fn passes(&mut self, level: Level, template: &'static str) -> bool {
        let window = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs() / 20);
        self.passes_in(window, level, template)
    }

    fn passes_in(&mut self, window: u64, level: Level, template: &'static str) -> bool {
        let current = (level, template, window);
        let repeated = self.last == Some(current);
        self.last = Some(current);
        !repeated
    }
}

const FAILED_TEMPLATE: &str = "Failed to export %s to %s, error code: %s, error details: %s";
const TRANSIENT_TEMPLATE: &str =
    "Transient error %s encountered while exporting %s to %s, retrying in %.2fs. Error details: %s";
const SHUTDOWN_ABORT_TEMPLATE: &str = "Shutdown in progress, aborting retry.";
const SHUT_DOWN_BATCH_TEMPLATE: &str = "Exporter already shutdown, ignoring batch";
const SHUT_DOWN_CALL_TEMPLATE: &str = "Exporter already shutdown, ignoring call";

/// The retry loop around one channel.
struct Sender {
    channel: Channel,
    /// The target as the stock exporter names it in its log lines.
    endpoint: String,
    retryable: CodeSet,
    shutdown: Arc<ShutdownSignal>,
    jitter: Jitter,
    filter: DuplicateFilter,
}

impl Sender {
    /// A record of the exporter's logger, unless the filter drops it. `template` is the
    /// message before its arguments are formatted, which is what the filter compares.
    fn log(&mut self, level: Level, template: &'static str, message: &str) {
        if self.filter.passes(level, template) {
            diag::log(level, LOGGER, message);
        }
    }

    /// Sends the length-prefixed `message` within `timeout` in total: up to [`MAX_RETRYS`]
    /// attempts separated by the server's `RetryInfo` delay or `2**n * uniform(0.8, 1.2)`
    /// seconds, giving up on a code that is not retryable, when the backoff would overrun the
    /// deadline, or on shutdown. The first `UNAVAILABLE` also drops the connection, as the
    /// stock exporter re-creates its channel.
    fn send(&mut self, message: &[u8], timeout: Duration) -> ExportResult {
        let deadline = deadline_after(timeout);
        for retry_num in 0..MAX_RETRYS {
            let status = match self.channel.unary(message, deadline) {
                Ok(_) => return ExportResult::Success,
                Err(status) => status,
            };
            let backoff = status
                .retry_delay
                .unwrap_or_else(|| self.jitter.backoff(retry_num));
            if status.code == Code::Unavailable && retry_num == 0 {
                self.channel.disconnect();
            }
            if !self.retryable.contains(status.code)
                || retry_num + 1 == MAX_RETRYS
                || backoff > deadline.saturating_duration_since(Instant::now())
                || self.shutdown.is_set()
            {
                let message = format!(
                    "Failed to export traces to {}, error code: {}, error details: {}",
                    self.endpoint, status.code, status.message
                );
                self.log(Level::Error, FAILED_TEMPLATE, &message);
                return ExportResult::Failure;
            }
            let message = format!(
                "Transient error {} encountered while exporting traces to {}, retrying in {:.2}s. Error details: {}",
                status.code,
                self.endpoint,
                backoff.as_secs_f64(),
                status.message
            );
            self.log(Level::Warning, TRANSIENT_TEMPLATE, &message);
            if self.shutdown.wait(backoff) {
                self.log(
                    Level::Warning,
                    SHUTDOWN_ABORT_TEMPLATE,
                    SHUTDOWN_ABORT_TEMPLATE,
                );
                break;
            }
        }
        ExportResult::Failure
    }
}

/// `OTLPSpanExporter` over gRPC: sends spans as `ExportTraceServiceRequest` to
/// `TraceService/Export` of a plaintext (h2c) collector. Connects lazily and keeps the HTTP/2
/// connection between exports.
pub struct OtlpGrpcExporter {
    /// Kept to rebuild the exporter in a forked child whose own was in flight at the fork.
    config: GrpcConfig,
    timeout: Duration,
    sender: Sender,
    gzip: Option<Gzip>,
    shutdown: Arc<ShutdownSignal>,
    /// Prefix and serialised request of the batch being exported.
    message: Vec<u8>,
    compressed: Vec<u8>,
}

impl OtlpGrpcExporter {
    /// Builds an exporter from `config` without connecting.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Unsupported`] for an endpoint that needs TLS (use the stock exporter), or
    /// whatever else `GrpcConfig::validate` rejects.
    pub fn new(config: GrpcConfig) -> Result<Self, ConfigError> {
        let target = config.validate()?;
        let gzip = config.compression == Compression::Gzip;
        let user_agent = format!("{USER_AGENT} grpc-rustotel/{}", env!("CARGO_PKG_VERSION"));
        let headers = request_headers(&target, &user_agent, gzip, &config.headers);
        let shutdown = Arc::new(ShutdownSignal::default());
        Ok(OtlpGrpcExporter {
            timeout: config.timeout,
            sender: Sender {
                endpoint: target.authority.clone(),
                channel: Channel::new(target, headers),
                retryable: config.retryable_codes,
                shutdown: Arc::clone(&shutdown),
                jitter: Jitter::new(),
                filter: DuplicateFilter::default(),
            },
            gzip: gzip.then(Gzip::new),
            shutdown,
            message: Vec::new(),
            compressed: Vec::new(),
            config,
        })
    }

    /// A handle that can wake this exporter's retry backoff from another thread.
    pub fn shutdown_handle(&self) -> ShutdownHandle {
        ShutdownHandle(Arc::clone(&self.shutdown))
    }

    fn is_shut_down(&mut self) -> bool {
        let down = self.shutdown.is_set();
        if down {
            self.sender.log(
                Level::Warning,
                SHUT_DOWN_BATCH_TEMPLATE,
                SHUT_DOWN_BATCH_TEMPLATE,
            );
        }
        down
    }

    /// Frames the serialised request in `self.message` (compressing once, not per attempt:
    /// the payload is the same) and sends it.
    fn deliver(&mut self) -> ExportResult {
        let framed = match &mut self.gzip {
            None => write_prefix(&mut self.message, false).map(|()| &self.message),
            Some(gzip) => {
                self.compressed.clear();
                self.compressed.resize(PREFIX_LEN, 0);
                gzip.compress(&self.message[PREFIX_LEN..], &mut self.compressed);
                write_prefix(&mut self.compressed, true).map(|()| &self.compressed)
            }
        };
        match framed {
            Some(message) => self.sender.send(message, self.timeout),
            None => {
                diag::error(
                    LOGGER,
                    "Failed to export traces: the batch exceeds the 4 GiB message limit",
                );
                ExportResult::Failure
            }
        }
    }
}

impl SpanExporter for OtlpGrpcExporter {
    fn export(&mut self, spans: &[Arc<SpanData>]) -> ExportResult {
        if self.is_shut_down() {
            return ExportResult::Failure;
        }
        self.message.clear();
        self.message.resize(PREFIX_LEN, 0);
        encode_export_request(spans, &mut self.message);
        self.deliver()
    }

    fn shutdown(&mut self) {
        if !self.shutdown.set() {
            self.sender.log(
                Level::Warning,
                SHUT_DOWN_CALL_TEMPLATE,
                SHUT_DOWN_CALL_TEMPLATE,
            );
            return;
        }
        self.sender.channel.disconnect();
    }

    /// Wakes a retry backoff from the thread that times out `shutdown`.
    fn cancel_handle(&self) -> Option<CancelHandle> {
        let handle = self.shutdown_handle();
        Some(Arc::new(move || handle.signal()))
    }

    /// The connection belongs to the parent process after a `fork`.
    fn after_fork_child(&mut self) {
        self.sender.channel.disconnect();
        self.sender.jitter.reseed();
    }

    /// Rebuilds the exporter, with a connection of its own, from its validated configuration.
    fn factory(&self) -> Option<ExporterFactory> {
        let config = self.config.clone();
        Some(Arc::new(move || {
            match OtlpGrpcExporter::new(config.clone()) {
                Ok(exporter) => Some(Box::new(exporter) as Box<dyn SpanExporter>),
                Err(error) => {
                    diag::error(LOGGER, &format!("Unable to rebuild the exporter: {error}"));
                    None
                }
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_repeat_of_the_previous_record_in_the_window_is_dropped() {
        let mut filter = DuplicateFilter::default();
        assert!(filter.passes_in(7, Level::Warning, TRANSIENT_TEMPLATE));
        assert!(!filter.passes_in(7, Level::Warning, TRANSIENT_TEMPLATE));
        assert!(!filter.passes_in(7, Level::Warning, TRANSIENT_TEMPLATE));
        // another message, another level, another window: not a repeat
        assert!(filter.passes_in(7, Level::Error, FAILED_TEMPLATE));
        assert!(filter.passes_in(7, Level::Warning, TRANSIENT_TEMPLATE));
        assert!(filter.passes_in(8, Level::Warning, TRANSIENT_TEMPLATE));
        assert!(filter.passes_in(8, Level::Error, TRANSIENT_TEMPLATE));
        // only the previous record counts
        assert!(filter.passes_in(8, Level::Warning, SHUTDOWN_ABORT_TEMPLATE));
        assert!(filter.passes_in(8, Level::Error, TRANSIENT_TEMPLATE));
        assert!(filter.passes_in(8, Level::Warning, TRANSIENT_TEMPLATE));
    }
}
