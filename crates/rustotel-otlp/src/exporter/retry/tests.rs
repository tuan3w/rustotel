// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `_OTLPHTTPClient` against a scripted transport and a manual clock, the Rust form of
//! `exporter/opentelemetry-exporter-otlp-common/tests/test_http_client.py`.

use super::*;
use rustotel_core::diag::{capture, Level};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use super::super::http::ErrorKind;

const EPOCH: f64 = 1_700_000_000.0;

/// `_mock_clock`: time moves only when a test or the retry wait advances it.
#[derive(Clone)]
struct FakeClock {
    origin: Instant,
    elapsed: Rc<Cell<Duration>>,
    waits: Rc<RefCell<Vec<f64>>>,
    /// `shutdown()` called by another thread while the retry sleeps.
    shutdown_while_waiting: Rc<Cell<bool>>,
}

impl FakeClock {
    fn new() -> Self {
        FakeClock {
            origin: Instant::now(),
            elapsed: Rc::default(),
            waits: Rc::default(),
            shutdown_while_waiting: Rc::default(),
        }
    }

    fn advance(&self, by: Duration) {
        self.elapsed.set(self.elapsed.get() + by);
    }

    fn waits(&self) -> Vec<f64> {
        self.waits.borrow().clone()
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        self.origin + self.elapsed.get()
    }

    fn unix_time(&self) -> f64 {
        EPOCH + self.elapsed.get().as_secs_f64()
    }

    fn wait(&self, shutdown: &ShutdownSignal, timeout: Duration) -> bool {
        self.waits.borrow_mut().push(timeout.as_secs_f64());
        self.advance(timeout);
        if self.shutdown_while_waiting.get() {
            shutdown.set();
        }
        shutdown.is_set()
    }
}

enum Reply {
    Now(Result<Response, HttpError>),
    /// The request takes `Duration` before it fails or answers.
    After(Duration, Result<Response, HttpError>),
}

/// `_TestHTTPTransport`.
struct ScriptedTransport {
    replies: VecDeque<Reply>,
    posts: Vec<(Vec<u8>, Duration)>,
    closed: bool,
    clock: FakeClock,
}

impl Post for ScriptedTransport {
    fn post(&mut self, body: &[u8], timeout: Duration) -> Result<Response, HttpError> {
        self.posts.push((body.to_vec(), timeout));
        match self.replies.pop_front().expect("a scripted reply") {
            Reply::Now(result) => result,
            Reply::After(took, result) => {
                self.clock.advance(took);
                result
            }
        }
    }

    fn disconnect(&mut self) {
        self.closed = true;
    }
}

fn status(code: u16, reason: &str) -> Reply {
    Reply::Now(Ok(Response {
        status: code,
        reason: reason.to_owned(),
        retry_after: None,
    }))
}

fn status_retry_after(code: u16, reason: &str, header: &str) -> Reply {
    Reply::Now(Ok(Response {
        status: code,
        reason: reason.to_owned(),
        retry_after: Some(header.to_owned()),
    }))
}

fn failure(kind: ErrorKind, message: &str) -> Reply {
    Reply::Now(Err(HttpError::new(kind, message)))
}

fn sender(replies: Vec<Reply>) -> (Sender<ScriptedTransport, FakeClock>, FakeClock) {
    let clock = FakeClock::new();
    let transport = ScriptedTransport {
        replies: replies.into(),
        posts: Vec::new(),
        closed: false,
        clock: clock.clone(),
    };
    let sender = Sender::with(
        transport,
        clock.clone(),
        Arc::new(ShutdownSignal::default()),
        Jitter::with_amplitude(0.0),
    );
    (sender, clock)
}

fn secs(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds)
}

fn messages(records: &[diag::Record]) -> Vec<(Level, &str)> {
    records
        .iter()
        .map(|record| (record.level, record.message.as_str()))
        .collect()
}

#[test]
fn test_export_success_status_codes() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-common/tests/test_http_client.py::TestOTLPHTTPClient::test_export_success_status_codes
    for (code, reason) in [(200, "OK"), (204, "No Content"), (302, "Found")] {
        let (mut sender, _) = sender(vec![status(code, reason)]);
        assert_eq!(
            sender.send(b"payload", secs(5.0)),
            ExportResult::Success,
            "{code}"
        );
        assert_eq!(sender.transport.posts.len(), 1);
    }
}

#[test]
fn test_export_request_arguments() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_request_arguments
    let (mut sender, _) = sender(vec![status(200, "OK")]);
    assert_eq!(sender.send(b"payload", secs(3.0)), ExportResult::Success);
    assert_eq!(
        sender.transport.posts,
        vec![(b"payload".to_vec(), secs(3.0))]
    );
}

#[test]
fn test_export_retryable_status_codes() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_retryable_status_codes
    for (code, reason) in [
        (429, "Too Many Requests"),
        (502, "Bad Gateway"),
        (503, "Service Unavailable"),
        (504, "Gateway Timeout"),
    ] {
        let (mut sender, clock) = sender(vec![status(code, reason), status(200, "OK")]);
        assert_eq!(
            sender.send(b"payload", secs(5.0)),
            ExportResult::Success,
            "{code}"
        );
        assert_eq!(sender.transport.posts.len(), 2);
        assert_eq!(clock.waits(), [1.0]);
    }
}

#[test]
fn test_export_connection_errors() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_connection_errors
    let (mut sender, _) = sender(vec![
        failure(ErrorKind::Connection, "connection failed"),
        status(200, "OK"),
    ]);
    assert_eq!(sender.send(b"payload", secs(5.0)), ExportResult::Success);
    let posts = &sender.transport.posts;
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].1, secs(5.0));
    assert!(posts[1].1 <= posts[0].1);
    assert!(posts[1].1 > Duration::ZERO);
}

#[test]
fn a_read_timeout_is_a_connection_error_too() {
    // `is_connection_error` covers `ReadTimeout`/`Timeout` since 1.45: repeated at once and
    // retried after a backoff
    let (mut sender, clock) = sender(vec![
        failure(ErrorKind::Timeout, "read timed out"),
        failure(ErrorKind::Timeout, "read timed out"),
        status(200, "OK"),
    ]);
    assert_eq!(sender.send(b"payload", secs(5.0)), ExportResult::Success);
    assert_eq!(sender.transport.posts.len(), 3);
    assert_eq!(clock.waits(), [1.0]);
}

#[test]
fn test_export_non_retryable_errors() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_non_retryable_errors
    let cases = [
        (status(400, "Bad Request"), "code: 400, reason: Bad Request"),
        (
            status(408, "Request Timeout"),
            "code: 408, reason: Request Timeout",
        ),
        (
            status(500, "Internal Server Error"),
            "code: 500, reason: Internal Server Error",
        ),
        (status(501, ""), "code: 501, reason: unknown"),
        (
            failure(ErrorKind::Other, "request failed"),
            "code: None, reason: request failed",
        ),
    ];
    for (reply, expected) in cases {
        let (mut sender, clock) = sender(vec![reply]);
        let (result, logs) = capture(|| sender.send(b"payload", secs(5.0)));
        assert_eq!(result, ExportResult::Failure, "{expected}");
        assert_eq!(
            messages(&logs),
            [(
                Level::Error,
                format!("Failed to export spans batch {expected}").as_str()
            )]
        );
        assert_eq!(sender.transport.posts.len(), 1);
        assert!(clock.waits().is_empty());
    }
}

#[test]
fn test_export_with_shutdown() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_with_shutdown
    let (mut sender, clock) = sender(vec![status(503, "Service Unavailable")]);
    sender.shutdown.set();
    let (result, logs) = capture(|| sender.send(b"payload", secs(5.0)));
    assert_eq!(result, ExportResult::Failure);
    assert_eq!(
        messages(&logs),
        [(
            Level::Error,
            "Failed to export spans batch due to timeout, max retries or shutdown."
        )]
    );
    assert!(clock.waits().is_empty());
}

#[test]
fn test_shutdown_closes_transport() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_shutdown_closes_transport
    let (mut sender, _) = sender(vec![]);
    sender.disconnect();
    assert!(sender.transport.closed);
}

#[test]
fn test_export_timeout_decreases_per_retry() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_timeout_decreases_per_retry
    let (mut sender, _) = sender(vec![
        status(503, "Service Unavailable"),
        status(503, "Service Unavailable"),
        status(200, "OK"),
    ]);
    // retry=0: wait(1.0) -> time=1.0, retry=1: wait(2.0) -> time=3.0, success
    assert_eq!(sender.send(b"payload", secs(10.0)), ExportResult::Success);
    let timeouts: Vec<Duration> = sender.transport.posts.iter().map(|post| post.1).collect();
    assert_eq!(timeouts, [secs(10.0), secs(9.0), secs(7.0)]);
}

#[test]
fn test_export_backoff_exhausts_remaining_timeout() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_backoff_exhausts_remaining_timeout
    let (mut sender, clock) = sender(vec![
        status(503, "Service Unavailable"),
        status(503, "Service Unavailable"),
    ]);
    // timeout=1.5: retry=0 backoff=1.0 fits -> wait(1.0) -> time=1.0
    // retry=1 backoff=2.0 > 0.5 remaining -> give up
    let (result, logs) = capture(|| sender.send(b"payload", secs(1.5)));
    assert_eq!(result, ExportResult::Failure);
    assert_eq!(sender.transport.posts.len(), 2);
    assert_eq!(clock.waits(), [1.0]);
    assert_eq!(
        messages(&logs),
        [
            (
                Level::Warning,
                "Transient error Service Unavailable encountered while exporting spans batch, retrying in 1.00s."
            ),
            (
                Level::Error,
                "Failed to export spans batch due to timeout, max retries or shutdown."
            ),
        ]
    );
}

fn exhaust_max_retries() {
    let (mut sender, clock) = sender((0..6).map(|_| status(503, "Service Unavailable")).collect());
    assert_eq!(sender.send(b"payload", secs(1000.0)), ExportResult::Failure);
    assert_eq!(sender.transport.posts.len(), 6);
    assert_eq!(clock.waits(), [1.0, 2.0, 4.0, 8.0, 16.0]);
}

#[test]
fn test_export_exhausts_max_retries() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_exhausts_max_retries
    exhaust_max_retries();
}

#[test]
fn test_export_max_retries() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_export_max_retries
    exhaust_max_retries();
}

#[test]
fn test_export_connection_error_gets_reduced_timeout() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_connection_error_gets_reduced_timeout
    let (mut sender, _) = sender(vec![
        Reply::After(
            secs(2.0),
            Err(HttpError::new(ErrorKind::Connection, "stale connection")),
        ),
        status(200, "OK"),
    ]);
    // `_submit`: deadline=0+5=5.0, after the first request time=2.0, remaining=3.0
    assert_eq!(sender.send(b"payload", secs(5.0)), ExportResult::Success);
    assert_eq!(sender.transport.posts.len(), 2);
    assert_eq!(sender.transport.posts[1].1, secs(3.0));
}

#[test]
fn a_connection_error_that_used_the_whole_deadline_is_not_repeated() {
    // `(remaining := deadline - time.time()) > 0` fails: the error stands, and the backoff
    // (1 s) cannot fit either
    let (mut sender, clock) = sender(vec![Reply::After(
        secs(5.0),
        Err(HttpError::new(ErrorKind::Timeout, "read timed out")),
    )]);
    let (result, logs) = capture(|| sender.send(b"payload", secs(5.0)));
    assert_eq!(result, ExportResult::Failure);
    assert_eq!(sender.transport.posts.len(), 1);
    assert!(clock.waits().is_empty());
    assert_eq!(
        messages(&logs),
        [(
            Level::Error,
            "Failed to export spans batch due to timeout, max retries or shutdown."
        )]
    );
}

#[test]
fn test_export_retry_after_header_used_as_backoff() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_retry_after_header_used_as_backoff
    let (mut sender, clock) = sender(vec![
        status_retry_after(429, "Too Many Requests", "5"),
        status(200, "OK"),
    ]);
    assert_eq!(sender.send(b"payload", secs(60.0)), ExportResult::Success);
    assert_eq!(sender.transport.posts.len(), 2);
    assert_eq!(clock.waits(), [5.0]);
}

#[test]
fn test_export_retry_after_header_exhausts_timeout() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_retry_after_header_exhausts_timeout
    let (mut sender, clock) = sender(vec![status_retry_after(503, "Service Unavailable", "10")]);
    assert_eq!(sender.send(b"payload", secs(3.0)), ExportResult::Failure);
    assert_eq!(sender.transport.posts.len(), 1);
    assert!(clock.waits().is_empty());
}

#[test]
fn test_export_retry_after_http_date() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_retry_after_http_date
    // 1_700_000_000 + 30 s is Tue, 14 Nov 2023 22:13:50 GMT
    let (mut sender, clock) = sender(vec![
        status_retry_after(503, "Service Unavailable", "Tue, 14 Nov 2023 22:13:50 GMT"),
        status(200, "OK"),
    ]);
    assert_eq!(sender.send(b"payload", secs(120.0)), ExportResult::Success);
    assert_eq!(sender.transport.posts.len(), 2);
    assert_eq!(clock.waits(), [30.0]);
}

#[test]
fn test_export_retry_after_http_date_in_past() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_retry_after_http_date_in_past
    let (mut sender, clock) = sender(vec![
        status_retry_after(429, "Too Many Requests", "Tue, 14 Nov 2023 22:12:50 GMT"),
        status(200, "OK"),
    ]);
    assert_eq!(sender.send(b"payload", secs(120.0)), ExportResult::Success);
    assert_eq!(sender.transport.posts.len(), 2);
    assert_eq!(clock.waits(), [0.0]);
}

#[test]
fn test_export_retry_after_malformed() {
    // ported from test_http_client.py::TestOTLPHTTPClient::test_export_retry_after_malformed
    let (mut sender, clock) = sender(vec![
        status_retry_after(503, "Service Unavailable", "not-a-date"),
        status(200, "OK"),
    ]);
    assert_eq!(sender.send(b"payload", secs(60.0)), ExportResult::Success);
    assert_eq!(sender.transport.posts.len(), 2);
    // no usable Retry-After: exponential backoff 2**0 * uniform(1, 1)
    assert_eq!(clock.waits(), [1.0]);
}

#[test]
fn retry_after_is_read_on_retryable_statuses_only() {
    for code in [400, 500] {
        let (mut sender, clock) = sender(vec![status_retry_after(code, "No", "1")]);
        assert_eq!(sender.send(b"payload", secs(60.0)), ExportResult::Failure);
        assert_eq!(sender.transport.posts.len(), 1);
        assert!(clock.waits().is_empty());
    }
}

#[test]
fn a_shutdown_during_the_wait_aborts_the_retry() {
    let (mut sender, clock) = sender(vec![status(503, "Service Unavailable"), status(200, "OK")]);
    clock.shutdown_while_waiting.set(true);
    let (result, logs) = capture(|| sender.send(b"payload", secs(60.0)));
    assert_eq!(result, ExportResult::Failure);
    assert_eq!(sender.transport.posts.len(), 1);
    assert_eq!(
        messages(&logs),
        [
            (
                Level::Warning,
                "Transient error Service Unavailable encountered while exporting spans batch, retrying in 1.00s."
            ),
            (Level::Warning, "Shutdown in progress, aborting retry."),
        ]
    );
}

#[test]
fn connection_errors_exhaust_the_retries() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-http/tests/test_proto_span_exporter.py::TestOTLPSpanExporter::test_export_connection_error_records_metrics
    // (the metrics are not ported; every attempt posts twice)
    let (mut sender, clock) = sender(
        (0..12)
            .map(|_| failure(ErrorKind::Connection, "boom"))
            .collect(),
    );
    assert_eq!(sender.send(b"payload", secs(1000.0)), ExportResult::Failure);
    assert_eq!(sender.transport.posts.len(), 12);
    assert_eq!(clock.waits(), [1.0, 2.0, 4.0, 8.0, 16.0]);
}
