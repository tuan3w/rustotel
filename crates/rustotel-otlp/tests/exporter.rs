// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `OtlpHttpExporter` against a scriptable `std::net::TcpListener` HTTP server.
//!
//! Ported from `exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py`
//! of opentelemetry-python 1.45.3 (the python tests intercept `requests` with `mocket`; here the
//! real transport talks to a local server). The resolution of the environment variables is
//! tested in `src/config.rs`, the retry loop against a scripted transport and a manual clock in
//! `src/exporter/retry/tests.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "test code"
)]

#[path = "support/logs.rs"]
mod logs;
#[path = "support/python.rs"]
mod python;
#[path = "support/server.rs"]
mod server;

use logs::{capture_logs, logs_containing};
use python::{verify_gzip_with_python, verify_zlib_with_python};
use rustotel_core::{
    BoundedAttributes, BoundedVec, ExportResult, InstrumentationScope, Resource, SpanContext,
    SpanData, SpanExporter, SpanKind, Status, TraceFlags, TraceState,
};
use rustotel_otlp::encode::encode_export_request;
use rustotel_otlp::{Compression, OtlpConfig, OtlpHttpExporter};
use server::{closed_port_url, Reply, Req, Server};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn basic_span() -> Arc<SpanData> {
    Arc::new(SpanData {
        name: "name".to_owned(),
        context: SpanContext::new(
            0x3E0C63257DE34C926F9EFCD03927272E,
            0x34BF92DEEFC58C92,
            false,
            TraceFlags::SAMPLED,
            Arc::new(TraceState::new()),
        ),
        parent: None,
        kind: SpanKind::Internal,
        start_time: 1,
        end_time: Some(2),
        attributes: BoundedAttributes::new(None, None),
        events: BoundedVec::new(None),
        links: BoundedVec::new(None),
        status: Status::unset(),
        resource: Arc::new(Resource::empty()),
        scope: Arc::new(InstrumentationScope::default()),
    })
}

fn config(url: &str, timeout_secs: f64) -> OtlpConfig {
    OtlpConfig {
        endpoint: url.to_owned(),
        timeout: Duration::from_secs_f64(timeout_secs),
        ..OtlpConfig::default()
    }
}

fn exporter(url: &str, timeout_secs: f64) -> OtlpHttpExporter {
    OtlpHttpExporter::new(config(url, timeout_secs)).unwrap()
}

fn encoded(spans: &[Arc<SpanData>]) -> Vec<u8> {
    let mut out = Vec::new();
    encode_export_request(spans, &mut out);
    out
}

fn ok_server() -> Server {
    Server::start(|_, _| Reply::status(200, "OK"))
}

fn status_with_header(code: u16, reason: &str, header: &str) -> Reply {
    Reply::Raw(
        format!("HTTP/1.1 {code} {reason}\r\n{header}\r\nContent-Length: 0\r\n\r\n").into_bytes(),
        false,
    )
}

#[test]
fn test_default_endpoint_and_headers() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_default_endpoint_and_headers
    // (the defaults of the config and the headers the exporter really puts on the wire)
    let cfg = OtlpConfig::default();
    assert_eq!(cfg.endpoint, "http://localhost:4318/v1/traces");
    assert_eq!(cfg.timeout, Duration::from_secs(10));
    assert_eq!(cfg.compression, Compression::None);
    assert!(cfg.headers.is_empty());

    let server = ok_server();
    let mut exp = exporter(&server.url(), 5.0);
    let spans = [basic_span()];
    assert_eq!(exp.export(&spans), ExportResult::Success);
    let req = &server.requests()[0];
    assert_eq!(req.request_line, "POST /v1/traces HTTP/1.1");
    assert_eq!(req.header("Content-Type"), Some("application/x-protobuf"));
    assert_eq!(
        req.header("User-Agent"),
        Some(rustotel_otlp::exporter::USER_AGENT)
    );
    assert_eq!(req.header("Host"), Some(server.addr.to_string().as_str()));
    assert_eq!(req.header("Content-Encoding"), None);
    assert_eq!(
        req.header("Content-Length"),
        Some(req.body.len().to_string().as_str())
    );
    assert_eq!(req.body, encoded(&spans));
}

#[test]
fn test_export_success_status_codes() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-common/tests/test_http_client.py::TestOTLPHTTPClient::test_export_success_status_codes
    // `200 <= status < 400`; a redirect is a success and is not followed
    for (code, reason) in [
        (200, "OK"),
        (201, "Created"),
        (202, "Accepted"),
        (204, "No Content"),
        (299, "Whatever"),
        (302, "Found"),
    ] {
        let server = Server::start(move |_, _| {
            Reply::Raw(
                format!(
                    "HTTP/1.1 {code} {reason}\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n"
                )
                .into_bytes(),
                false,
            )
        });
        let mut exp = exporter(&server.url(), 5.0);
        assert_eq!(
            exp.export(&[basic_span()]),
            ExportResult::Success,
            "status {code}"
        );
        assert_eq!(server.requests().len(), 1);
    }
}

#[test]
fn test_export_non_retryable_status_codes() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_export_non_retryable_status_codes
    capture_logs();
    for (code, reason) in [
        (400, "Bad Request-nr"),
        (401, "Unauthorized-nr"),
        (403, "Forbidden-nr"),
        (404, "Not Found-nr"),
        (408, "Request Timeout-nr"),
        (413, "Payload-nr"),
        (500, "Internal Server Error-nr"),
        (501, "Not Implemented-nr"),
    ] {
        let server = Server::start(move |_, _| Reply::status(code, reason));
        let started = Instant::now();
        assert_eq!(
            exporter(&server.url(), 5.0).export(&[basic_span()]),
            ExportResult::Failure,
            "status {code}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "must not back off for {code}"
        );
        assert_eq!(server.requests().len(), 1, "status {code}");
        let logged = logs_containing(&format!(
            "Failed to export spans batch code: {code}, reason: {reason}"
        ));
        assert_eq!(logged.len(), 1, "{code}: {logged:?}");
        assert_eq!(
            logged[0].1,
            "opentelemetry.exporter.otlp.proto.http.trace_exporter"
        );
    }
}

#[test]
fn test_export_retryable_status_codes() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_export_retryable_status_codes
    // (real backoff: 2**0 * uniform(0.8, 1.2) seconds)
    capture_logs();
    std::thread::scope(|scope| {
        for (code, reason) in [
            (429, "Too Many Requests-rt"),
            (502, "Bad Gateway-rt"),
            (503, "Service Unavailable-rt"),
            (504, "Gateway Timeout-rt"),
        ] {
            scope.spawn(move || {
                let server = Server::start(move |i, _| {
                    if i == 0 {
                        Reply::status(code, reason)
                    } else {
                        Reply::status(200, "OK")
                    }
                });
                let mut exp = exporter(&server.url(), 30.0);
                let before = Instant::now();
                assert_eq!(
                    exp.export(&[basic_span()]),
                    ExportResult::Success,
                    "{code}"
                );
                let took = before.elapsed().as_secs_f64();
                assert!((0.7..1.5).contains(&took), "{code}: {took}");
                let reqs = server.requests();
                assert_eq!(reqs.len(), 2, "{code}");
                // the retry re-sends the same body on the kept-alive connection
                assert_eq!(reqs[0].body, reqs[1].body);
                assert_eq!(server.connection_count(), 1);
                assert_eq!(
                    logs_containing(&format!(
                        "Transient error {reason} encountered while exporting spans batch, retrying in"
                    ))
                    .len(),
                    1
                );
            });
        }
    });
}

#[test]
fn test_retry_timeout_records_metrics() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_retry_timeout_records_metrics
    // (the metrics are not ported). Two 503s in a 1.5 s budget: the second backoff (2 s) does
    // not fit, so the export gives up after the second request.
    capture_logs();
    let server = Server::start(|_, _| Reply::status(503, "UNAVAILABLE-t1"));
    let mut exp = exporter(&server.url(), 1.5);
    let before = Instant::now();
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Failure);
    let took = before.elapsed().as_secs_f64();
    assert_eq!(server.requests().len(), 2);
    assert!(0.75 < took && took < 1.5, "{took}");
    let warned = logs_containing(
        "Transient error UNAVAILABLE-t1 encountered while exporting spans batch, retrying in",
    );
    assert_eq!(warned.len(), 1, "{warned:?}");
}

#[test]
fn retry_gives_up_with_the_timeout_message() {
    capture_logs();
    let server = Server::start(|_, _| Reply::status(503, "ISE-t2"));
    let mut exp = exporter(&server.url(), 1.5);
    let message = "Failed to export spans batch due to timeout, max retries or shutdown.";
    let n = logs_containing(message).len();
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Failure);
    // other tests may log the same message concurrently
    assert!(logs_containing(message).len() > n);
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn test_export_retry_after_header() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_export_retry_after_header
    // (a 1 s delay instead of 5 s: the delay replaces the 0.8-1.2 s backoff exactly)
    capture_logs();
    let server = Server::start(|i, _| {
        if i == 0 {
            status_with_header(429, "Too Many Requests-ra", "Retry-After: 1")
        } else {
            Reply::status(200, "OK")
        }
    });
    let mut exp = exporter(&server.url(), 60.0);
    let before = Instant::now();
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    let took = before.elapsed().as_secs_f64();
    assert_eq!(server.requests().len(), 2);
    assert!((0.95..1.35).contains(&took), "{took}");
    assert_eq!(
        logs_containing("Transient error Too Many Requests-ra encountered while exporting spans batch, retrying in 1.00s.")
            .len(),
        1
    );
}

#[test]
fn test_export_retry_after_header_http_date() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_export_retry_after_header_http_date
    // A date in the past is a zero delay; one far in the future does not fit the deadline.
    // (the exact delay of a near date is in `src/exporter/retry_after.rs`)
    capture_logs();
    let past = Server::start(|i, _| {
        if i == 0 {
            status_with_header(503, "Past-ra", "Retry-After: Thu, 01 Jan 1970 00:00:00 GMT")
        } else {
            Reply::status(200, "OK")
        }
    });
    let before = Instant::now();
    assert_eq!(
        exporter(&past.url(), 60.0).export(&[basic_span()]),
        ExportResult::Success
    );
    assert!(before.elapsed() < Duration::from_millis(500));
    assert_eq!(past.requests().len(), 2);
    assert_eq!(
        logs_containing(
            "Transient error Past-ra encountered while exporting spans batch, retrying in 0.00s."
        )
        .len(),
        1
    );

    let future = Server::start(|_, _| {
        status_with_header(
            503,
            "Future-ra",
            "Retry-After: Fri, 31 Dec 9999 23:59:59 GMT",
        )
    });
    let before = Instant::now();
    assert_eq!(
        exporter(&future.url(), 60.0).export(&[basic_span()]),
        ExportResult::Failure
    );
    assert!(before.elapsed() < Duration::from_millis(500));
    assert_eq!(future.requests().len(), 1);
}

#[test]
fn retry_after_is_ignored_on_statuses_that_are_not_retried() {
    capture_logs();
    let server = Server::start(|_, _| status_with_header(500, "ISE-ra", "Retry-After: 0"));
    assert_eq!(
        exporter(&server.url(), 5.0).export(&[basic_span()]),
        ExportResult::Failure
    );
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn repeated_retry_after_headers_are_joined_like_requests() {
    // `"5, 6"` is neither a number nor a date: the exponential backoff applies
    capture_logs();
    let server = Server::start(|i, _| {
        if i == 0 {
            status_with_header(503, "Joined-ra", "Retry-After: 5\r\nretry-after: 6")
        } else {
            Reply::status(200, "OK")
        }
    });
    let before = Instant::now();
    assert_eq!(
        exporter(&server.url(), 10.0).export(&[basic_span()]),
        ExportResult::Success
    );
    assert!((0.7..1.5).contains(&before.elapsed().as_secs_f64()));
}

#[test]
fn test_export_connection_error() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_export_connection_error
    // The first connection is dropped after the request: the transport repeats it at once.
    let server = Server::start(|i, _| {
        if i == 0 {
            Reply::Close
        } else {
            Reply::status(200, "OK")
        }
    });
    let mut exp = exporter(&server.url(), 5.0);
    let before = Instant::now();
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    assert!(before.elapsed() < Duration::from_millis(500));
    assert_eq!(server.requests().len(), 2);
    assert_eq!(server.connection_count(), 2);
}

#[test]
fn test_export_no_collector_available_retryable() {
    // The server accepts and drops every connection (python: ConnectionError). Each attempt
    // posts twice, the second time with what is left of the deadline.
    capture_logs();
    let server = Server::start(|_, _| Reply::Close);
    let mut exp = exporter(&server.url(), 1.5);
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Failure);
    assert!(
        server.connection_count() > 2,
        "{}",
        server.connection_count()
    );
    assert!(!logs_containing(
        "Transient error Connection aborted: remote end closed connection without response"
    )
    .is_empty());
}

#[test]
fn connection_refused_is_retryable_and_posts_twice_per_attempt() {
    capture_logs();
    let url = closed_port_url();
    let mut exp = exporter(&url, 1.5);
    let before = Instant::now();
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Failure);
    let took = before.elapsed().as_secs_f64();
    assert!(
        0.75 < took && took < 1.5,
        "one backoff then give up: {took}"
    );
    assert!(!logs_containing(&format!(
        "connection to {}",
        url.trim_start_matches("http://")
            .trim_end_matches("/v1/traces")
    ))
    .is_empty());
}

#[test]
fn a_read_timeout_is_a_connection_error_that_used_the_whole_deadline() {
    // `ReadTimeout` is retryable since 1.45; the deadline is spent, so there is no repeat
    // and the backoff does not fit: one request, the give-up message
    capture_logs();
    let server = Server::start(|_, _| Reply::Hang);
    let mut exp = exporter(&server.url(), 0.5);
    let message = "Failed to export spans batch due to timeout, max retries or shutdown.";
    let before = Instant::now();
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Failure);
    let took = before.elapsed().as_secs_f64();
    assert_eq!(server.requests().len(), 1);
    assert!((0.4..0.9).contains(&took), "{took}");
    assert!(!logs_containing(message).is_empty());
}

#[test]
fn test_timeout_set_correctly() {
    // The python test asserts the `timeout=` kwarg of the POST is ~0.4 s; the observable
    // equivalent: a server that never answers makes the export return after ~0.4 s.
    let server = Server::start(|_, _| Reply::Hang);
    let mut exp = exporter(&server.url(), 0.4);
    let before = Instant::now();
    exp.export(&[basic_span()]);
    let took = before.elapsed().as_secs_f64();
    assert!((0.35..0.75).contains(&took), "{took}");
}

#[test]
fn a_zero_timeout_fails_without_a_request() {
    // `requests` refuses a zero timeout: the export fails with that error, nothing is sent
    capture_logs();
    let server = ok_server();
    let mut cfg = config(&server.url(), 1.0);
    cfg.timeout = Duration::ZERO;
    let mut exp = OtlpHttpExporter::new(cfg).unwrap();
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Failure);
    assert!(server.requests().is_empty());
    assert!(!logs_containing(
        "Failed to export spans batch code: None, reason: Attempted to set connect timeout to 0.0, but the timeout cannot be set to a value less than or equal to 0."
    )
    .is_empty());
}

#[test]
fn test_shutdown_interrupts_retry_backoff() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_shutdown_interrupts_retry_backoff
    capture_logs();
    let server = Server::start(|_, _| Reply::status(503, "UNAVAILABLE-t4"));
    let mut exp = exporter(&server.url(), 1.5);
    let handle = exp.shutdown_handle();
    let spans = [basic_span()];
    let before = Instant::now();
    let thread = std::thread::spawn(move || exp.export(&spans));
    // Wait for the first attempt to fail, then enter a ~1 second backoff.
    std::thread::sleep(Duration::from_millis(50));
    handle.signal();
    assert_eq!(thread.join().unwrap(), ExportResult::Failure);
    assert!(
        before.elapsed() < Duration::from_millis(500),
        "{:?}",
        before.elapsed()
    );
    assert_eq!(
        logs_containing(
            "Transient error UNAVAILABLE-t4 encountered while exporting spans batch, retrying in"
        )
        .len(),
        1
    );
    // the two messages are emitted in that order
    let all: Vec<String> = logs_containing("").into_iter().map(|l| l.2).collect();
    let t = all
        .iter()
        .position(|m| m.contains("UNAVAILABLE-t4"))
        .unwrap();
    assert!(all[t..]
        .iter()
        .any(|m| m == "Shutdown in progress, aborting retry."));
}

// not in upstream: the exporter a forked child rebuilds (`SpanExporter::factory`) is a fresh
// one: it delivers to the same endpoint even though the original is shut down.
#[test]
fn factory_rebuilds_an_independent_exporter_from_the_config() {
    let server = ok_server();
    let mut original = exporter(&server.url(), 5.0);
    let factory = original
        .factory()
        .expect("the otlp exporter can be rebuilt");
    original.shutdown();
    let mut rebuilt = factory().expect("a validated config builds again");
    assert!(rebuilt.cancel_handle().is_some());
    assert_eq!(rebuilt.export(&[basic_span()]), ExportResult::Success);
    assert_eq!(original.export(&[basic_span()]), ExportResult::Failure);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn test_export_after_shutdown() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_export_after_shutdown
    capture_logs();
    let server = ok_server();
    let mut exp = exporter(&server.url(), 5.0);
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    exp.shutdown();
    let before = logs_containing("Exporter already shutdown, ignoring batch").len();
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Failure);
    assert_eq!(
        logs_containing("Exporter already shutdown, ignoring batch").len(),
        before + 1
    );
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn test_shutdown_idempotent() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_shutdown_idempotent
    capture_logs();
    let server = ok_server();
    let mut exp = exporter(&server.url(), 5.0);
    exp.shutdown();
    let before = logs_containing("Exporter already shutdown, ignoring call").len();
    exp.shutdown();
    assert_eq!(
        logs_containing("Exporter already shutdown, ignoring call").len(),
        before + 1
    );
    assert!(server.requests().is_empty());
}

#[test]
fn test_max_request_size_default() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_max_request_size_default
    assert_eq!(OtlpConfig::default().max_request_size, 64 * 1024 * 1024);
}

#[test]
fn test_oversized_payload_dropped_before_send() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_oversized_payload_dropped_before_send
    capture_logs();
    let server = ok_server();
    let mut cfg = config(&server.url(), 5.0);
    cfg.max_request_size = 1;
    let mut exp = OtlpHttpExporter::new(cfg).unwrap();
    let spans = [basic_span()];
    let size = encoded(&spans).len();
    assert_eq!(exp.export(&spans), ExportResult::Failure);
    assert!(server.requests().is_empty());
    let logged = logs_containing(&format!(
        "Dropping span batch: serialized size {size} bytes exceeds max_request_size 1 bytes."
    ));
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(
        logged[0].1,
        "opentelemetry.exporter.otlp.proto.http.trace_exporter"
    );
    assert_eq!(
        exp.export_serialized(&encoded(&spans)),
        ExportResult::Failure
    );
    assert!(server.requests().is_empty());
}

#[test]
fn a_batch_at_the_limit_is_sent() {
    let server = ok_server();
    let spans = [basic_span()];
    let mut cfg = config(&server.url(), 5.0);
    cfg.max_request_size = i64::try_from(encoded(&spans).len()).unwrap();
    let mut exp = OtlpHttpExporter::new(cfg).unwrap();
    assert_eq!(exp.export(&spans), ExportResult::Success);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn test_max_request_size_zero_disables() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_max_request_size_zero_disables
    // and ...::test_negative_max_request_size_disables_limit
    for limit in [0, -1, i64::MIN] {
        let server = ok_server();
        let mut cfg = config(&server.url(), 5.0);
        cfg.max_request_size = limit;
        let mut exp = OtlpHttpExporter::new(cfg).unwrap();
        assert_eq!(
            exp.export(&[basic_span()]),
            ExportResult::Success,
            "{limit}"
        );
        assert_eq!(server.requests().len(), 1);
    }
}

#[test]
fn test_oversized_payload_measured_before_compression() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_oversized_payload_measured_before_compression
    let spans: Vec<Arc<SpanData>> = (0..200).map(|_| basic_span()).collect();
    let uncompressed = encoded(&spans).len();
    let server = ok_server();
    let mut cfg = config(&server.url(), 5.0);
    cfg.compression = Compression::Gzip;
    cfg.max_request_size = 0;
    assert_eq!(
        OtlpHttpExporter::new(cfg.clone()).unwrap().export(&spans),
        ExportResult::Success
    );
    let compressed = server.requests()[0].body.len();
    let limit = (compressed + uncompressed) / 2;
    // the discriminating condition: compressed < limit < uncompressed
    assert!(compressed < limit && limit < uncompressed);
    cfg.max_request_size = i64::try_from(limit).unwrap();
    assert_eq!(
        OtlpHttpExporter::new(cfg).unwrap().export(&spans),
        ExportResult::Failure
    );
    assert_eq!(server.requests().len(), 1);
}

fn compression_round_trip() {
    let spans: Vec<Arc<SpanData>> = (0..300).map(|_| basic_span()).collect();
    let raw = encoded(&spans);
    for compression in [Compression::None, Compression::Gzip, Compression::Deflate] {
        let server = ok_server();
        let mut cfg = config(&server.url(), 5.0);
        cfg.compression = compression;
        assert_eq!(
            OtlpHttpExporter::new(cfg).unwrap().export(&spans),
            ExportResult::Success
        );
        let req = &server.requests()[0];
        match compression {
            Compression::None => {
                assert_eq!(req.header("Content-Encoding"), None);
                assert_eq!(req.body, raw);
            }
            Compression::Gzip => {
                assert_eq!(req.header("Content-Encoding"), Some("gzip"));
                verify_gzip_with_python(&[(req.body.clone(), raw.clone())]);
            }
            Compression::Deflate => {
                assert_eq!(req.header("Content-Encoding"), Some("deflate"));
                verify_zlib_with_python(&[(req.body.clone(), raw.clone())]);
            }
            other => panic!("unexpected compression {other:?}"),
        }
    }
}

#[test]
fn test_compression_options() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_compression_options
    compression_round_trip();
}

#[test]
fn test_export_compresses_payload() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-common/tests/test_http_client.py::TestOTLPHTTPClient::test_export_compresses_payload
    compression_round_trip();
}

#[test]
fn keep_alive_connection_is_reused() {
    let server = ok_server();
    let mut exp = exporter(&server.url(), 5.0);
    for _ in 0..5 {
        assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    }
    assert_eq!(server.requests().len(), 5);
    assert_eq!(server.connection_count(), 1);
}

#[test]
fn stale_keep_alive_connection_is_replaced() {
    // the server answers and closes without announcing `Connection: close`
    let server = Server::start(|_, _| {
        Reply::Raw(
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec(),
            true,
        )
    });
    let mut exp = exporter(&server.url(), 5.0);
    for _ in 0..4 {
        assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(server.requests().len(), 4);
    assert_eq!(server.connection_count(), 4);
}

#[test]
fn stale_connection_is_retried_once_immediately() {
    // The connection dies right after the request of the second export: the transport re-posts
    // on a new connection without any backoff.
    let server = Server::start(|i, _| {
        if i == 1 {
            Reply::Close
        } else {
            Reply::status(200, "OK")
        }
    });
    let mut exp = exporter(&server.url(), 5.0);
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    let before = Instant::now();
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    assert!(before.elapsed() < Duration::from_millis(500));
    assert_eq!(server.requests().len(), 3);
    assert_eq!(server.connection_count(), 2);
}

#[test]
fn connection_close_header_drops_the_connection() {
    let server = Server::start(|_, _| {
        Reply::Raw(
            b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".to_vec(),
            false,
        )
    });
    let mut exp = exporter(&server.url(), 5.0);
    for _ in 0..3 {
        assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    }
    assert_eq!(server.connection_count(), 3);
}

#[test]
fn http10_response_is_not_kept_alive() {
    let server = Server::start(|_, _| {
        Reply::Raw(
            b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec(),
            false,
        )
    });
    let mut exp = exporter(&server.url(), 5.0);
    for _ in 0..3 {
        assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    }
    assert_eq!(server.connection_count(), 3);
}

#[test]
fn response_bodies_are_drained_and_connection_reused() {
    let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: application/x-protobuf\r\n\r\n5;ext=1\r\nhello\r\n0A\r\n0123456789\r\n0\r\nTrailer: x\r\n\r\n".to_vec();
    let with_length = b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nhello world".to_vec();
    let continue_first =
        b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc".to_vec();
    let no_content = b"HTTP/1.1 204 No Content\r\n\r\n".to_vec();
    let empty_chunked =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n".to_vec();
    let replies = Arc::new([
        chunked,
        with_length,
        continue_first,
        no_content,
        empty_chunked,
    ]);
    let n = replies.len();
    let server = {
        let replies = replies.clone();
        Server::start(move |i, _| Reply::Raw(replies[i % replies.len()].clone(), false))
    };
    let mut exp = exporter(&server.url(), 5.0);
    for _ in 0..n * 2 {
        assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    }
    assert_eq!(server.requests().len(), n * 2);
    assert_eq!(
        server.connection_count(),
        1,
        "framing errors would have desynchronised the connection"
    );
}

#[test]
fn error_response_with_chunked_body_is_reported() {
    capture_logs();
    let body = b"HTTP/1.1 400 Bad Request-chunked\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nbad!\r\n0\r\n\r\n".to_vec();
    let server = Server::start(move |_, _| Reply::Raw(body.clone(), false));
    assert_eq!(
        exporter(&server.url(), 5.0).export(&[basic_span()]),
        ExportResult::Failure
    );
    assert_eq!(
        logs_containing("code: 400, reason: Bad Request-chunked").len(),
        1
    );
}

#[test]
fn close_delimited_body_is_read_to_eof() {
    let server =
        Server::start(|_, _| Reply::Raw(b"HTTP/1.1 200 OK\r\n\r\nbody until eof".to_vec(), true));
    let mut exp = exporter(&server.url(), 5.0);
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    assert_eq!(server.connection_count(), 2);
}

#[test]
fn garbage_status_line_is_a_retryable_connection_error() {
    capture_logs();
    let server = Server::start(|_, _| Reply::Raw(b"not http at all\r\n\r\n".to_vec(), true));
    assert_eq!(
        exporter(&server.url(), 1.2).export(&[basic_span()]),
        ExportResult::Failure
    );
    assert!(!logs_containing("bad status line 'not http at all'").is_empty());
}

#[test]
fn custom_headers_override_defaults() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_custom_headers
    // (the constructor form; the environment forms are in `src/config.rs`). Configured headers
    // override the defaults case-insensitively.
    let server = ok_server();
    let mut cfg = config(&server.url(), 5.0);
    cfg.headers = vec![
        ("x-api-key".to_owned(), "secret".to_owned()),
        ("user-agent".to_owned(), "Overridden".to_owned()),
        ("content-type".to_owned(), "application/custom".to_owned()),
    ];
    let mut exp = OtlpHttpExporter::new(cfg).unwrap();
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    let req = &server.requests()[0];
    assert_eq!(req.header("x-api-key"), Some("secret"));
    assert_eq!(req.header("User-Agent"), Some("Overridden"));
    assert_eq!(req.header("Content-Type"), Some("application/custom"));
    assert_eq!(
        req.headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case("user-agent"))
            .count(),
        1
    );
}

#[test]
fn invalid_headers_are_rejected_at_construction() {
    let mut cfg = config("http://127.0.0.1:1/v1/traces", 1.0);
    cfg.headers = vec![("bad name".to_owned(), "v".to_owned())];
    assert!(OtlpHttpExporter::new(cfg.clone()).is_err());
    cfg.headers = vec![("good".to_owned(), "line\r\nbreak".to_owned())];
    assert!(OtlpHttpExporter::new(cfg).is_err());
}

#[test]
fn https_and_schemeless_endpoints_are_errors() {
    let err = |url: &str| {
        OtlpHttpExporter::new(config(url, 1.0))
            .err()
            .expect("must fail")
            .to_string()
    };
    assert!(err("https://collector:4318/v1/traces").contains("https://"));
    assert!(err("example.com/1234").contains("No scheme"));
    assert!(err("ftp://x/").contains("scheme"));
    assert!(err("http:///path").contains("No host"));
}

#[test]
fn query_string_and_userinfo_are_sent() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_custom_endpoint
    // (a custom host, port and path; the environment forms are in `src/config.rs`)
    let server = ok_server();
    let url = format!(
        "http://user:p%40ss@{}/custom/path?a=1&b=2#frag",
        server.addr
    );
    let mut exp = exporter(&url, 5.0);
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    let req = &server.requests()[0];
    assert_eq!(req.request_line, "POST /custom/path?a=1&b=2 HTTP/1.1");
    // base64("user:p@ss")
    assert_eq!(req.header("Authorization"), Some("Basic dXNlcjpwQHNz"));
}

#[test]
fn gzip_body_decodes_with_python() {
    let server = ok_server();
    let mut cfg = config(&server.url(), 5.0);
    cfg.compression = Compression::Gzip;
    let mut exp = OtlpHttpExporter::new(cfg).unwrap();
    let spans: Vec<Arc<SpanData>> = (0..300).map(|_| basic_span()).collect();
    let raw = encoded(&spans);
    for _ in 0..2 {
        assert_eq!(exp.export(&spans), ExportResult::Success);
    }
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    for req in &reqs {
        assert_eq!(req.header("Content-Encoding"), Some("gzip"));
        assert!(
            req.body.len() < raw.len() / 5,
            "{} vs {}",
            req.body.len(),
            raw.len()
        );
    }
    verify_gzip_with_python(&[
        (reqs[0].body.clone(), raw.clone()),
        (reqs[1].body.clone(), raw),
    ]);
}

#[test]
fn deflate_body_is_a_zlib_stream_decoded_by_python() {
    // `Compression.Deflate`: `zlib.compress(data)` + `Content-Encoding: deflate`
    let server = ok_server();
    let mut cfg = config(&server.url(), 5.0);
    cfg.compression = Compression::Deflate;
    let mut exp = OtlpHttpExporter::new(cfg).unwrap();
    let spans: Vec<Arc<SpanData>> = (0..300).map(|_| basic_span()).collect();
    let raw = encoded(&spans);
    assert_eq!(exp.export(&spans), ExportResult::Success);
    let req = &server.requests()[0];
    assert_eq!(req.header("Content-Encoding"), Some("deflate"));
    assert_eq!(&req.body[..2], [0x78, 0x9c]);
    assert!(req.body.len() < raw.len() / 5);
    verify_zlib_with_python(&[(req.body.clone(), raw)]);
}

#[test]
fn large_body_round_trips() {
    let server = Server::start(|_, req: &Req| {
        assert!(req.body.len() > 200_000);
        Reply::status(200, "OK")
    });
    let mut exp = exporter(&server.url(), 10.0);
    let data = std::fs::read(format!(
        "{}/tests/golden/big_batch.bin",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    assert_eq!(exp.export_serialized(&data), ExportResult::Success);
    assert_eq!(server.requests()[0].body, data);
}

#[test]
fn empty_batch_is_posted_like_python() {
    let server = ok_server();
    let mut exp = exporter(&server.url(), 5.0);
    assert_eq!(exp.export(&[]), ExportResult::Success);
    assert!(server.requests()[0].body.is_empty());
}

#[test]
fn after_fork_child_forgets_the_connection() {
    let server = ok_server();
    let mut exp = exporter(&server.url(), 5.0);
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    exp.after_fork_child();
    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
    assert_eq!(server.connection_count(), 2);
}

#[test]
fn counts_concurrent_exporters_independently() {
    let hits = Arc::new(AtomicUsize::new(0));
    let server = {
        let hits = hits.clone();
        Server::start(move |_, _| {
            hits.fetch_add(1, Ordering::SeqCst);
            Reply::status(200, "OK")
        })
    };
    let url = server.url();
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let url = url.clone();
            std::thread::spawn(move || {
                let mut exp = exporter(&url, 5.0);
                for _ in 0..10 {
                    assert_eq!(exp.export(&[basic_span()]), ExportResult::Success);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(hits.load(Ordering::SeqCst), 40);
    assert_eq!(server.connection_count(), 4);
}

#[test]
fn trait_cancel_handle_interrupts_backoff_and_fork_hook_resets_connection() {
    capture_logs();
    let server = Server::start(|_, _| Reply::status(503, "UNAVAILABLE-t9"));
    let mut exp = exporter(&server.url(), 5.0);
    let cancel = SpanExporter::cancel_handle(&exp).expect("cancel handle");
    let thread = std::thread::spawn(move || {
        let r = exp.export(&[basic_span()]);
        SpanExporter::after_fork_child(&mut exp);
        r
    });
    std::thread::sleep(Duration::from_millis(100));
    let before = Instant::now();
    cancel();
    assert_eq!(thread.join().unwrap(), ExportResult::Failure);
    assert!(before.elapsed() < Duration::from_millis(300));
}
