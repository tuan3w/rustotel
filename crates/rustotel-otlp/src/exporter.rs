// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! HTTP/1.1 OTLP span exporter on `std::net`.
//!
//! Ports `OTLPSpanExporter` (`exporter/otlp/proto/http/trace_exporter/__init__.py`,
//! opentelemetry-python 1.45.3): `export` (encode, `max_request_size`, send) and `shutdown`;
//! `force_flush` is a no-op in Python too (nothing is buffered). Sending is the
//! `_OTLPHTTPClient` of `opentelemetry-exporter-otlp-common` (`retry`) over the transport of
//! `opentelemetry-exporter-http-transport`, here a minimal keep-alive HTTP/1.1 client instead
//! of `requests`, plain `http://` only; deviations are tabulated in `porting/otlp.md`.

mod backoff;
mod headers;
mod http;
mod retry;
mod retry_after;
mod shutdown;

use crate::config::{Compression, ConfigError, OtlpConfig};
use crate::encode::encode_export_request;
use crate::gzip::Gzip;
use headers::header_block;
use http::Transport;
use retry::Sender;
use rustotel_core::diag;
use rustotel_core::export::{CancelHandle, ExporterFactory};
use rustotel_core::{ExportResult, SpanData, SpanExporter};

use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) use backoff::{Jitter, MAX_RETRYS};
pub use headers::USER_AGENT;
pub use shutdown::ShutdownHandle;
pub(crate) use shutdown::ShutdownSignal;

const LOGGER: &str = "opentelemetry.exporter.otlp.proto.http.trace_exporter";

/// `now + timeout`, saturating at a point so far away it never fires (a huge configured timeout
/// must not overflow `Instant`).
pub(crate) fn deadline_from(now: Instant, timeout: Duration) -> Instant {
    const CENTURY: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);
    now.checked_add(timeout).unwrap_or(now + CENTURY)
}

pub(crate) fn deadline_after(timeout: Duration) -> Instant {
    deadline_from(Instant::now(), timeout)
}

/// The request body encoding, owning the compressor state reused between exports.
enum Codec {
    Identity,
    Gzip(Gzip),
    /// `Content-Encoding: deflate`: a zlib stream.
    Zlib(Gzip),
}

impl Codec {
    fn new(compression: Compression) -> Self {
        match compression {
            Compression::None => Codec::Identity,
            Compression::Gzip => Codec::Gzip(Gzip::new()),
            Compression::Deflate => Codec::Zlib(Gzip::new()),
        }
    }

    /// The body to send: `input` itself, or its compressed form written into `scratch`.
    fn encode<'a>(&mut self, input: &'a [u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
        match self {
            Codec::Identity => input,
            Codec::Gzip(gzip) => {
                scratch.clear();
                gzip.compress(input, scratch);
                scratch
            }
            Codec::Zlib(gzip) => {
                scratch.clear();
                gzip.compress_zlib(input, scratch);
                scratch
            }
        }
    }
}

/// `OTLPSpanExporter`: POSTs spans as `ExportTraceServiceRequest` protobuf to an OTLP/HTTP
/// collector. Connects lazily and keeps the connection alive between exports.
pub struct OtlpHttpExporter {
    /// Kept to rebuild the exporter after a fork, see [`SpanExporter::factory`].
    config: OtlpConfig,
    timeout: Duration,
    sender: Sender,
    codec: Codec,
    shutdown: Arc<ShutdownSignal>,
    encode_buf: Vec<u8>,
    compress_buf: Vec<u8>,
}

impl OtlpHttpExporter {
    /// Builds an exporter from `config` without connecting.
    ///
    /// # Errors
    ///
    /// Whatever [`OtlpConfig::validate`] rejects: an endpoint that is not plain `http://`,
    /// header names or values that are not valid HTTP.
    pub fn new(config: OtlpConfig) -> Result<Self, ConfigError> {
        let endpoint = config.parsed_endpoint()?;
        let block = header_block(&config, &endpoint);
        let shutdown = Arc::new(ShutdownSignal::default());
        Ok(OtlpHttpExporter {
            timeout: config.timeout,
            sender: Sender::new(Transport::new(endpoint, block), Arc::clone(&shutdown)),
            codec: Codec::new(config.compression),
            config,
            shutdown,
            encode_buf: Vec::new(),
            compress_buf: Vec::new(),
        })
    }

    /// A handle that can wake this exporter's retry backoff from another thread.
    pub fn shutdown_handle(&self) -> ShutdownHandle {
        ShutdownHandle(Arc::clone(&self.shutdown))
    }

    /// Exports an already serialised `ExportTraceServiceRequest`: the retry loop of
    /// `OTLPSpanExporter.export`. Returns `Failure` once the exporter is shut down.
    pub fn export_serialized(&mut self, serialized: &[u8]) -> ExportResult {
        if self.is_shut_down() {
            return ExportResult::Failure;
        }
        self.deliver(serialized)
    }

    fn is_shut_down(&self) -> bool {
        let down = self.shutdown.is_set();
        if down {
            diag::warn(LOGGER, "Exporter already shutdown, ignoring batch");
        }
        down
    }

    /// `_is_request_too_large`, then compresses (once, not per attempt: the payload is the same)
    /// and sends.
    fn deliver(&mut self, serialized: &[u8]) -> ExportResult {
        let limit = self.config.max_request_size;
        if limit > 0 && u64::try_from(limit).is_ok_and(|limit| serialized.len() as u64 > limit) {
            diag::warn(
                LOGGER,
                &format!(
                    "Dropping span batch: serialized size {} bytes exceeds max_request_size {limit} bytes.",
                    serialized.len()
                ),
            );
            return ExportResult::Failure;
        }
        let body = self.codec.encode(serialized, &mut self.compress_buf);
        self.sender.send(body, self.timeout)
    }
}

impl SpanExporter for OtlpHttpExporter {
    fn export(&mut self, spans: &[Arc<SpanData>]) -> ExportResult {
        if self.is_shut_down() {
            return ExportResult::Failure;
        }
        let mut buf = std::mem::take(&mut self.encode_buf);
        buf.clear();
        encode_export_request(spans, &mut buf);
        let result = self.deliver(&buf);
        self.encode_buf = buf;
        result
    }

    fn shutdown(&mut self) {
        if !self.shutdown.set() {
            diag::warn(LOGGER, "Exporter already shutdown, ignoring call");
            return;
        }
        self.sender.disconnect();
    }

    /// Wakes a retry backoff from the thread that times out `shutdown`.
    fn cancel_handle(&self) -> Option<CancelHandle> {
        let handle = self.shutdown_handle();
        Some(Arc::new(move || handle.signal()))
    }

    /// Rebuilds the exporter from its configuration, which already passed [`OtlpConfig::validate`].
    fn factory(&self) -> Option<ExporterFactory> {
        let config = self.config.clone();
        Some(Arc::new(move || {
            match OtlpHttpExporter::new(config.clone()) {
                Ok(exporter) => Some(Box::new(exporter) as Box<dyn SpanExporter>),
                Err(error) => {
                    diag::error(LOGGER, &format!("Unable to rebuild the exporter: {error}"));
                    None
                }
            }
        }))
    }

    /// The idle keep-alive socket and the jitter sequence belong to the parent process after a
    /// `fork`.
    fn after_fork_child(&mut self) {
        self.sender.disconnect();
        self.sender.reseed();
    }
}
