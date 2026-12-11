// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `OtlpGrpcExporter` against real gRPC peers: a grpcio server (grpc-core, the stack the stock
//! exporter talks to) and a python-h2 server (an independent HTTP/2 and HPACK implementation
//! that records the headers as python-hpack decodes them). Both are Python processes started with
//! `$RUSTOTEL_TEST_PYTHON` (else `python3`; it needs grpcio, python-h2 and the OTLP protos); see `grpc_interop/*.py` for what they can be told to do.
//!
//! The retry, deadline and shutdown scenarios port `test_otlp_exporter_mixin.py` of
//! opentelemetry-python 1.45.3, which runs the stock exporter against a grpcio mock server.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "test code"
)]

#[path = "grpc_interop/harness.rs"]
mod harness;

use harness::{capture_logs, encoded, logs_with, spans, Proxy, PyServer};
use rustotel_core::{ExportResult, SpanExporter};
use rustotel_otlp::{Code, CodeSet, Compression, GrpcConfig, OtlpGrpcExporter};
use std::time::{Duration, Instant};

const SERVER_MAX: usize = 64 << 20;
const WAIT: Duration = Duration::from_secs(10);

fn exporter_with(url: &str, timeout: f64, tweak: impl FnOnce(&mut GrpcConfig)) -> OtlpGrpcExporter {
    capture_logs();
    let mut config = GrpcConfig {
        endpoint: url.to_owned(),
        timeout: Duration::from_secs_f64(timeout),
        ..GrpcConfig::default()
    };
    tweak(&mut config);
    OtlpGrpcExporter::new(config).unwrap()
}

fn exporter(url: &str, timeout: f64) -> OtlpGrpcExporter {
    exporter_with(url, timeout, |_| {})
}

fn authority(server: &PyServer) -> String {
    format!("127.0.0.1:{}", server.port)
}

fn timed<T>(f: impl FnOnce() -> T) -> (T, f64) {
    let start = Instant::now();
    let value = f();
    (value, start.elapsed().as_secs_f64())
}

fn always(server: &mut PyServer, behaviour: &str) {
    server.send(&format!(r#"{{"default": {behaviour}}}"#));
}

// grpcio server -----------------------------------------------------------------------------

#[test]
fn every_span_arrives_and_the_request_is_what_the_encoder_produces() {
    let server = PyServer::grpcio(0, SERVER_MAX);
    let mut exporter = exporter(&server.url(), 10.0);
    let batch = spans(50, 20);
    assert_eq!(exporter.export(&batch), ExportResult::Success);
    let records = server.wait_records(1, WAIT);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].body, encoded(&batch));
    let names: Vec<String> = (0..50).map(|i| format!("span-{i}")).collect();
    assert_eq!(records[0].spans, names);
    assert!(records[0]
        .meta("user-agent")
        .unwrap()
        .starts_with("rustotel/"));
    let remaining = records[0].remaining.unwrap();
    assert!(
        (5.0..=10.0).contains(&remaining),
        "grpc-timeout reached the server: {remaining}"
    );
}

#[test]
fn metadata_reaches_the_handler_and_binary_metadata_is_base64_on_the_wire() {
    let server = PyServer::grpcio(0, SERVER_MAX);
    let mut exporter = exporter_with(&server.url(), 10.0, |c| {
        c.headers = vec![
            ("x-api-key".to_owned(), "k 1".to_owned()),
            ("authorization".to_owned(), "Bearer t".to_owned()),
            ("trace-bin".to_owned(), "\u{1}\u{2}\u{ff}".to_owned()),
        ];
    });
    assert_eq!(exporter.export(&spans(1, 1)), ExportResult::Success);
    let record = &server.wait_records(1, WAIT)[0];
    assert_eq!(record.meta("x-api-key"), Some("k 1"));
    assert_eq!(record.meta("authorization"), Some("Bearer t"));
    assert_eq!(record.meta("trace-bin"), Some("0102c3bf"));
}

#[test]
fn gzip_compressed_messages_are_decoded_by_grpc_core() {
    let server = PyServer::grpcio(0, SERVER_MAX);
    let mut exporter = exporter_with(&server.url(), 10.0, |c| c.compression = Compression::Gzip);
    let batch = spans(200, 50);
    assert_eq!(exporter.export(&batch), ExportResult::Success);
    assert_eq!(server.wait_records(1, WAIT)[0].body, encoded(&batch));
}

#[test]
fn many_sequential_exports_share_one_connection() {
    let server = PyServer::grpcio(0, SERVER_MAX);
    let proxy = Proxy::to(([127, 0, 0, 1], server.port).into());
    let mut exporter = exporter(&proxy.url(), 10.0);
    for round in 0..200 {
        let batch = spans(3 + round % 4, 10);
        assert_eq!(
            exporter.export(&batch),
            ExportResult::Success,
            "export {round}"
        );
    }
    assert_eq!(server.wait_records(200, WAIT).len(), 200);
    assert_eq!(proxy.accepted(), 1);
}

#[test]
fn an_unavailable_answer_is_retried_after_the_backoff() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    server.send(r#"{"queue": {"code": "UNAVAILABLE"}}"#);
    let mut exporter = exporter(&server.url(), 10.0);
    let batch = spans(5, 10);
    let (result, elapsed) = timed(|| exporter.export(&batch));
    assert_eq!(result, ExportResult::Success);
    assert!((0.7..2.5).contains(&elapsed), "{elapsed}");
    let records = server.wait_records(2, WAIT);
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].body, records[1].body);
}

/// `test_retry_info_is_respected`: the delay is read from the `google.rpc.retryinfo-bin` trailer.
#[test]
fn retry_info_sets_the_backoff() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    always(
        &mut server,
        r#"{"code": "UNAVAILABLE", "retry_ms": 200, "retry_via": "trailer"}"#,
    );
    let mut exporter = exporter(&server.url(), 10.0);
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Failure);
    assert_eq!(server.wait_records(6, WAIT).len(), 6);
    assert!(
        (0.9..2.0).contains(&elapsed),
        "five 200 ms waits, not 1+2+4+8+16 s: {elapsed}"
    );
}

/// The stock exporter reads no `RetryInfo` from `grpc-status-details-bin`: the jittered
/// exponential backoff applies (attempts at ~0, ~1 and ~3 s, then 4 s no longer fits in 4 s).
#[test]
fn retry_info_in_the_status_details_is_ignored() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    always(
        &mut server,
        r#"{"code": "UNAVAILABLE", "retry_ms": 100, "retry_via": "details"}"#,
    );
    let mut exporter = exporter(&server.url(), 4.0);
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Failure);
    assert_eq!(server.wait_records(3, WAIT).len(), 3);
    assert!((2.3..3.7).contains(&elapsed), "{elapsed}");
}

#[test]
fn resource_exhausted_with_retry_info_is_retried_at_the_servers_pace() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    always(
        &mut server,
        r#"{"code": "RESOURCE_EXHAUSTED", "retry_ms": 100, "retry_via": "trailer"}"#,
    );
    server.send(
        r#"{"queue": {"code": "RESOURCE_EXHAUSTED", "retry_ms": 100, "retry_via": "trailer"}}"#,
    );
    server.send(
        r#"{"queue": {"code": "RESOURCE_EXHAUSTED", "retry_ms": 100, "retry_via": "trailer"}}"#,
    );
    server.send(r#"{"queue": {}}"#);
    let mut exporter = exporter(&server.url(), 10.0);
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Success);
    assert_eq!(server.wait_records(3, WAIT).len(), 3);
    assert!(elapsed < 1.0, "{elapsed}");
}

#[test]
fn a_code_that_is_not_retryable_fails_at_once() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    always(
        &mut server,
        r#"{"code": "ALREADY_EXISTS", "message": "dup"}"#,
    );
    let mut exporter = exporter(&server.url(), 10.0);
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Failure);
    assert!(elapsed < 0.5, "{elapsed}");
    assert_eq!(server.wait_records(1, WAIT).len(), 1);
    let failures = logs_with(&[
        "Failed to export traces to",
        &authority(&server),
        "StatusCode.ALREADY_EXISTS",
        "dup",
    ]);
    assert_eq!(failures.len(), 1, "{failures:?}");
}

/// `test_retryable_error_codes_custom`.
#[test]
fn the_retryable_codes_are_configurable() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    always(&mut server, r#"{"code": "INTERNAL", "retry_ms": 100}"#);
    let tweak = |c: &mut GrpcConfig| c.retryable_codes = CodeSet::of(&[Code::Internal]);
    let mut exporter = exporter_with(&server.url(), 10.0, tweak);
    assert_eq!(exporter.export(&spans(1, 1)), ExportResult::Failure);
    assert_eq!(server.wait_records(6, WAIT).len(), 6);
    always(&mut server, r#"{"code": "UNAVAILABLE"}"#);
    assert_eq!(exporter.export(&spans(1, 1)), ExportResult::Failure);
    assert_eq!(
        server.wait_records(7, WAIT).len(),
        7,
        "UNAVAILABLE is no longer retried"
    );
}

/// `test_retry_not_made_if_would_exceed_timeout`: 1 s then 2 s backoffs fit in 4 s, the 4 s one
/// does not.
#[test]
fn a_retry_that_would_overrun_the_deadline_is_not_made() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    always(&mut server, r#"{"code": "UNAVAILABLE"}"#);
    let mut exporter = exporter(&server.url(), 4.0);
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Failure);
    assert_eq!(server.wait_records(3, WAIT).len(), 3);
    assert_eq!(server.records().len(), 3);
    assert!((2.35..3.65).contains(&elapsed), "{elapsed}");
}

/// `test_timeout_set_correctly`: the deadline reaches the server and ends a slow call.
#[test]
fn a_slow_server_hits_the_deadline() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    always(&mut server, r#"{"sleep": 3.0}"#);
    let mut exporter = exporter(&server.url(), 1.0);
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Failure);
    assert!((0.9..1.7).contains(&elapsed), "{elapsed}");
    let remaining = server.wait_records(1, WAIT)[0].remaining.unwrap();
    assert!(
        remaining <= 1.0,
        "the server saw the grpc-timeout: {remaining}"
    );
    let message = format!(
        "Failed to export traces to {}, error code: StatusCode.DEADLINE_EXCEEDED, error details: Deadline Exceeded",
        authority(&server)
    );
    assert_eq!(logs_with(&[&message]).len(), 1);
}

#[test]
fn a_delayed_answer_within_the_deadline_succeeds() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    always(&mut server, r#"{"sleep": 0.5}"#);
    let mut exporter = exporter(&server.url(), 5.0);
    let (result, elapsed) = timed(|| exporter.export(&spans(10, 10)));
    assert_eq!(result, ExportResult::Success);
    assert!((0.5..1.5).contains(&elapsed), "{elapsed}");
}

#[test]
fn partial_success_is_ignored_and_the_batch_counts_as_delivered() {
    // the stock exporter ignores the response body: a `partial_success` is neither retried nor
    // logged
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    always(
        &mut server,
        r#"{"partial": {"rejected": 3, "message": "bad-spans-ps"}}"#,
    );
    let mut exporter = exporter(&server.url(), 5.0);
    assert_eq!(exporter.export(&spans(10, 10)), ExportResult::Success);
    assert!(logs_with(&["bad-spans-ps"]).is_empty());
    assert_eq!(
        server.records().len(),
        1,
        "a partial success is not retried"
    );
}

#[test]
fn the_first_unavailable_answer_replaces_the_connection() {
    // ported from opentelemetry-python/exporter/opentelemetry-exporter-otlp-proto-grpc/tests/test_otlp_exporter_mixin.py::TestOTLPExporterMixin::test_unavailable_reconnects
    // The first `UNAVAILABLE` closes the channel and opens a new one, whatever the state of the
    // connection; other retryable codes keep it.
    for (code, connections) in [("UNAVAILABLE", 2), ("RESOURCE_EXHAUSTED", 1)] {
        let mut server = PyServer::grpcio(0, SERVER_MAX);
        server.send(&format!(
            r#"{{"queue": {{"code": "{code}", "retry_ms": 20}}}}"#
        ));
        let mut exporter = exporter(&server.url(), 10.0);
        assert_eq!(
            exporter.export(&spans(1, 1)),
            ExportResult::Success,
            "{code}"
        );
        assert_eq!(server.wait_records(2, WAIT).len(), 2);
        let mut peers: Vec<_> = server
            .records()
            .into_iter()
            .map(|record| record.peer)
            .collect();
        peers.sort();
        peers.dedup();
        assert_eq!(peers.len(), connections, "{code}: {peers:?}");
    }
}

#[test]
fn a_batch_far_beyond_the_flow_control_window_arrives_intact() {
    let server = PyServer::grpcio(0, SERVER_MAX);
    let mut exporter = exporter(&server.url(), 30.0);
    let batch = spans(3_000, 2_000);
    let wire = encoded(&batch);
    assert!(wire.len() > 6_000_000, "{}", wire.len());
    assert_eq!(exporter.export(&batch), ExportResult::Success);
    let record = &server.wait_records(1, WAIT)[0];
    assert_eq!(record.spans.len(), 3_000);
    assert!(
        record.body == wire,
        "the request differs after {} bytes",
        record.body.len()
    );
    assert_eq!(
        exporter.export(&spans(2, 1)),
        ExportResult::Success,
        "the connection survives"
    );
}

#[test]
fn a_message_over_the_servers_limit_is_refused_early_and_the_connection_stays_usable() {
    let server = PyServer::grpcio(0, 1 << 20);
    let proxy = Proxy::to(([127, 0, 0, 1], server.port).into());
    let mut exporter = exporter(&proxy.url(), 2.0);
    let (result, elapsed) = timed(|| exporter.export(&spans(1_500, 2_000)));
    assert_eq!(result, ExportResult::Failure);
    assert!(elapsed < 3.5, "{elapsed}");
    let refused = logs_with(&["RESOURCE_EXHAUSTED", &proxy.addr.to_string()]);
    assert!(!refused.is_empty());
    assert_eq!(exporter.export(&spans(2, 1)), ExportResult::Success);
    assert!(proxy.accepted() <= 2, "{}", proxy.accepted());
}

#[test]
fn a_graceful_server_shutdown_completes_the_call_in_flight_and_the_exporter_reconnects() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    let port = server.port;
    always(&mut server, r#"{"sleep": 1.0}"#);
    let mut exporter = exporter(&server.url(), 10.0);
    assert_eq!(
        exporter.export(&spans(2, 1)),
        ExportResult::Success,
        "connects"
    );
    let slow = std::thread::spawn(move || {
        let result = exporter.export(&spans(3, 1));
        (exporter, result)
    });
    server.wait_records(2, WAIT);
    server.stop(5.0);
    let (mut exporter, result) = slow.join().unwrap();
    assert_eq!(
        result,
        ExportResult::Success,
        "the stream was within the GOAWAY's last-stream-id"
    );

    let (down, _) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(down, ExportResult::Failure, "nothing listens any more");
    let mut restarted = PyServer::grpcio(port, SERVER_MAX);
    let (up, elapsed) = timed(|| exporter.export(&spans(4, 1)));
    assert_eq!(up, ExportResult::Success);
    assert!(elapsed < 5.0);
    assert_eq!(restarted.wait_records(1, WAIT)[0].spans.len(), 4);
    restarted.kill();
}

#[test]
fn a_killed_and_restarted_server_is_reached_again_without_waiting() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    let port = server.port;
    let mut exporter = exporter(&server.url(), 10.0);
    assert_eq!(exporter.export(&spans(2, 1)), ExportResult::Success);
    server.kill();
    let restarted = PyServer::grpcio(port, SERVER_MAX);
    let (result, elapsed) = timed(|| exporter.export(&spans(3, 1)));
    assert_eq!(result, ExportResult::Success);
    assert!(
        elapsed < 0.9,
        "no backoff for a connection that merely went stale: {elapsed}"
    );
    assert_eq!(restarted.wait_records(1, WAIT)[0].spans.len(), 3);
}

#[test]
fn an_idle_connection_cut_by_the_network_is_replaced() {
    let server = PyServer::grpcio(0, SERVER_MAX);
    let proxy = Proxy::to(([127, 0, 0, 1], server.port).into());
    let mut exporter = exporter(&proxy.url(), 10.0);
    assert_eq!(exporter.export(&spans(1, 1)), ExportResult::Success);
    proxy.sever_all();
    std::thread::sleep(Duration::from_millis(100));
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Success);
    assert!(elapsed < 0.9, "{elapsed}");
    assert_eq!(proxy.accepted(), 2);
}

#[test]
fn shutdown_wakes_a_sleeping_backoff() {
    let mut server = PyServer::grpcio(0, SERVER_MAX);
    always(&mut server, r#"{"code": "UNAVAILABLE"}"#);
    let mut exporter = exporter(&server.url(), 30.0);
    let handle = exporter.shutdown_handle();
    let worker = std::thread::spawn(move || timed(|| exporter.export(&spans(1, 1))));
    server.wait_records(1, WAIT);
    std::thread::sleep(Duration::from_millis(200));
    handle.signal();
    let (result, elapsed) = worker.join().unwrap();
    assert_eq!(result, ExportResult::Failure);
    assert!(
        elapsed < 0.9,
        "the first backoff is about a second: {elapsed}"
    );
    assert_eq!(server.records().len(), 1);
}

#[test]
fn nothing_is_exported_after_shutdown() {
    let server = PyServer::grpcio(0, SERVER_MAX);
    let mut exporter = exporter(&server.url(), 5.0);
    assert_eq!(exporter.export(&spans(1, 1)), ExportResult::Success);
    exporter.shutdown();
    assert_eq!(exporter.export(&spans(1, 1)), ExportResult::Failure);
    assert_eq!(server.records().len(), 1);
}

#[test]
fn an_unreachable_server_is_unavailable_until_the_deadline() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut exporter = exporter(&format!("http://127.0.0.1:{port}"), 2.0);
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Failure);
    assert!((0.7..3.0).contains(&elapsed), "{elapsed}");
    assert!(!logs_with(&[
        "Transient error StatusCode.UNAVAILABLE",
        &format!("127.0.0.1:{port}")
    ])
    .is_empty());
}

// python-h2 server --------------------------------------------------------------------------

#[test]
fn python_hpack_decodes_the_request_headers() {
    let server = PyServer::h2("{}");
    let mut exporter = exporter_with(&server.url(), 10.0, |c| {
        c.compression = Compression::Gzip;
        c.headers = vec![
            ("x-api-key".to_owned(), "k".to_owned()),
            ("authorization".to_owned(), "Bearer t".to_owned()),
        ];
    });
    assert_eq!(exporter.export(&spans(3, 3)), ExportResult::Success);
    let record = &server.wait_records(1, WAIT)[0];
    let headers: Vec<(&str, &str)> = record
        .headers
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect();
    let (timeout, fixed) = headers.split_last().unwrap();
    let authority = authority(&server);
    assert_eq!(
        fixed,
        [
            (":method", "POST"),
            (":scheme", "http"),
            (
                ":path",
                "/opentelemetry.proto.collector.trace.v1.TraceService/Export"
            ),
            (":authority", authority.as_str()),
            ("content-type", "application/grpc"),
            ("user-agent", fixed[5].1),
            ("te", "trailers"),
            ("grpc-encoding", "gzip"),
            ("grpc-accept-encoding", "identity"),
            ("x-api-key", "k"),
            ("authorization", "Bearer t"),
        ]
    );
    assert!(fixed[5].1.starts_with("rustotel/") && fixed[5].1.contains(" grpc-rustotel/"));
    let digits = timeout.1.len() - 1;
    assert_eq!(timeout.0, "grpc-timeout");
    assert!((1..=8).contains(&digits) && timeout.1[..digits].bytes().all(|b| b.is_ascii_digit()));
    assert!(
        timeout.1.ends_with(['n', 'u', 'm', 'S', 'M', 'H']),
        "{}",
        timeout.1
    );
    assert_eq!(record.body[0], 1, "compressed flag");
    assert_eq!(
        u32::from_be_bytes(record.body[1..5].try_into().unwrap()) as usize,
        record.body.len() - 5
    );
    assert!(server.protocol_errors().is_empty());
}

#[test]
fn huffman_coded_dynamic_table_responses_decode_across_many_calls() {
    let server = PyServer::h2(r#"{"response_hex": "0a0b"}"#);
    let mut exporter = exporter(&server.url(), 10.0);
    for round in 0..30 {
        assert_eq!(
            exporter.export(&spans(2, 5)),
            ExportResult::Success,
            "export {round}"
        );
    }
    assert_eq!(server.wait_records(30, WAIT).len(), 30);
    assert_eq!(server.connections(), 1);
    assert!(server.protocol_errors().is_empty());
}

#[test]
fn a_small_server_window_makes_the_client_wait_for_window_updates() {
    for options in [
        r#"{"initial_window": 4096}"#,
        r#"{"initial_window": 1000, "ack_chunk": 700}"#,
        r#"{"settings_mid": 2000}"#,
        r#"{"initial_window": 70000, "conn_window": 1000000}"#,
    ] {
        let server = PyServer::h2(options);
        let mut exporter = exporter(&server.url(), 30.0);
        let batch = spans(400, 800);
        let wire = encoded(&batch);
        assert_eq!(exporter.export(&batch), ExportResult::Success, "{options}");
        let record = &server.wait_records(1, WAIT)[0];
        assert!(
            record.body[5..] == wire[..],
            "{options}: the body arrived intact"
        );
        assert!(server.protocol_errors().is_empty(), "{options}");
    }
}

#[test]
fn a_response_header_block_in_continuation_frames_is_accepted_and_an_oversized_one_is_not() {
    let server = PyServer::h2(r#"{"big_header": 40000}"#);
    let mut first = exporter(&server.url(), 10.0);
    assert_eq!(first.export(&spans(1, 1)), ExportResult::Success);

    let server = PyServer::h2(r#"{"big_header": 100000}"#);
    let mut exporter = exporter(&server.url(), 4.0);
    assert_eq!(exporter.export(&spans(1, 1)), ExportResult::Failure);
    let logged = logs_with(&[&authority(&server)]);
    assert!(
        logged
            .iter()
            .any(|(_, m)| m.contains("header block too large")),
        "{logged:?} {:?}",
        server.protocol_errors()
    );
}

#[test]
fn server_pings_are_answered() {
    let server = PyServer::h2(r#"{"ping": true}"#);
    let mut exporter = exporter(&server.url(), 10.0);
    assert_eq!(exporter.export(&spans(1, 1)), ExportResult::Success);
    assert_eq!(exporter.export(&spans(1, 1)), ExportResult::Success);
    let deadline = Instant::now() + Duration::from_secs(3);
    while server.ping_acks() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(server.ping_acks() >= 2, "{}", server.ping_acks());
}

#[test]
fn a_goaway_after_a_response_moves_the_next_call_to_a_new_connection() {
    let server = PyServer::h2(r#"{"goaway_after": 1}"#);
    let mut exporter = exporter(&server.url(), 10.0);
    assert_eq!(exporter.export(&spans(1, 1)), ExportResult::Success);
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Success);
    assert!(elapsed < 0.9, "{elapsed}");
    assert_eq!(server.connections(), 2);
}

#[test]
fn a_request_lost_on_a_reused_connection_is_sent_once_more_on_a_fresh_one() {
    let server = PyServer::h2(r#"{"drop_request": 2}"#);
    let mut exporter = exporter(&server.url(), 10.0);
    assert_eq!(exporter.export(&spans(1, 1)), ExportResult::Success);
    let (result, elapsed) = timed(|| exporter.export(&spans(2, 1)));
    assert_eq!(result, ExportResult::Success);
    assert!(
        elapsed < 0.9,
        "replayed at once, not after a backoff: {elapsed}"
    );
    let records = server.wait_records(3, WAIT);
    assert_eq!(records.len(), 3, "the dropped request and its replay");
    assert_eq!(server.connections(), 2);
}

#[test]
fn an_early_trailers_only_answer_with_rst_stream_ends_the_call_and_keeps_the_connection() {
    let server = PyServer::h2(r#"{"initial_window": 4096, "early_status": 8}"#);
    let mut exporter = exporter(&server.url(), 1.5);
    let (result, elapsed) = timed(|| exporter.export(&spans(500, 800)));
    assert_eq!(result, ExportResult::Failure);
    assert!(elapsed < 3.0, "{elapsed}");
    assert!(!logs_with(&[
        "StatusCode.RESOURCE_EXHAUSTED",
        "too big",
        &authority(&server)
    ])
    .is_empty());
    assert_eq!(exporter.export(&spans(500, 800)), ExportResult::Failure);
    assert_eq!(
        server.connections(),
        1,
        "the reset stream did not cost the connection"
    );
    assert!(server.protocol_errors().is_empty());
}

// peers that misbehave at the transport level ------------------------------------------------

/// A TCP server that runs `behave` on every accepted connection, on its own thread.
fn rogue_server(behave: impl Fn(std::net::TcpStream) + Send + Sync + 'static) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let behave = std::sync::Arc::new(behave);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let behave = behave.clone();
            std::thread::spawn(move || behave(stream));
        }
    });
    port
}

/// Reads what the client sent first (its preface), then lets `reply` answer and holds the
/// connection open for a few seconds.
fn silent_after(reply: &'static [u8]) -> impl Fn(std::net::TcpStream) + Send + Sync + 'static {
    use std::io::{Read, Write};
    move |mut stream| {
        let mut sink = [0u8; 4096];
        let _ = stream.read(&mut sink);
        let _ = stream.write_all(reply);
        std::thread::sleep(Duration::from_secs(6));
    }
}

#[test]
fn a_server_that_never_speaks_http2_hits_the_deadline() {
    let port = rogue_server(silent_after(b""));
    let mut exporter = exporter(&format!("http://127.0.0.1:{port}"), 1.0);
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Failure);
    assert!((0.9..2.5).contains(&elapsed), "{elapsed}");
    let logged = logs_with(&[&format!("127.0.0.1:{port}"), "DEADLINE_EXCEEDED"]);
    assert!(!logged.is_empty());
}

#[test]
fn a_headers_frame_that_never_finishes_hits_the_deadline() {
    // HEADERS (stream 1, END_HEADERS) declaring 16384 bytes, of which 10 arrive.
    let port = rogue_server(silent_after(&[
        0x00, 0x40, 0x00, 0x01, 0x04, 0, 0, 0, 1, 0x88, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ]));
    let mut exporter = exporter(&format!("http://127.0.0.1:{port}"), 1.0);
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Failure);
    assert!((0.9..2.5).contains(&elapsed), "{elapsed}");
    assert!(!logs_with(&[&format!("127.0.0.1:{port}"), "DEADLINE_EXCEEDED"]).is_empty());
}

#[test]
fn a_frame_declaring_sixteen_megabytes_is_refused_without_buffering_it() {
    let port = rogue_server(silent_after(&[
        0xff, 0xff, 0xff, 0x01, 0x04, 0, 0, 0, 1, 0x88,
    ]));
    let mut exporter = exporter(&format!("http://127.0.0.1:{port}"), 1.5);
    let (result, elapsed) = timed(|| exporter.export(&spans(1, 1)));
    assert_eq!(result, ExportResult::Failure);
    assert!(elapsed < 3.0, "{elapsed}");
    let refused = logs_with(&[
        &format!("127.0.0.1:{port}"),
        "frame larger than 16384 bytes",
    ]);
    assert!(
        !refused.is_empty(),
        "{:?}",
        logs_with(&[&format!("127.0.0.1:{port}")])
    );
}
