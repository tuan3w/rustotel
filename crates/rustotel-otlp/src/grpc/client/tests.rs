use super::*;
use crate::grpc::hpack::Decoder;

fn decode_block(block: &[u8]) -> Vec<(String, String)> {
    let mut fields = Vec::new();
    Decoder::new(4096, 64 * 1024)
        .decode(block, |n, v| {
            fields.push((
                String::from_utf8_lossy(n).into_owned(),
                String::from_utf8_lossy(v).into_owned(),
            ));
        })
        .unwrap();
    fields
}

fn target() -> Target {
    Target {
        host: "localhost".to_owned(),
        port: 4317,
        authority: "localhost:4317".to_owned(),
    }
}

fn pairs(fields: &[(&str, &str)]) -> Vec<(String, String)> {
    fields
        .iter()
        .map(|&(n, v)| (n.to_owned(), v.to_owned()))
        .collect()
}

#[test]
fn the_request_headers_are_the_grpc_ones_in_pseudo_first_order() {
    let mut block = request_headers(&target(), "ua/1", false, &[]);
    block.extend_from_slice(&timeout_field(Duration::from_secs(10)));
    assert_eq!(
        decode_block(&block),
        pairs(&[
            (":method", "POST"),
            (":scheme", "http"),
            (
                ":path",
                "/opentelemetry.proto.collector.trace.v1.TraceService/Export"
            ),
            (":authority", "localhost:4317"),
            ("content-type", "application/grpc"),
            ("user-agent", "ua/1"),
            ("te", "trailers"),
            ("grpc-accept-encoding", "identity"),
            ("grpc-timeout", "10000000u"),
        ])
    );
}

#[test]
fn gzip_and_metadata_add_their_headers() {
    let metadata = pairs(&[
        ("x-key", "v"),
        ("authorization", "Bearer t"),
        ("trace-bin", "\u{1}\u{2}\u{3}\u{4}"),
    ]);
    let fields = decode_block(&request_headers(&target(), "ua", true, &metadata));
    assert_eq!(fields[7], ("grpc-encoding".to_owned(), "gzip".to_owned()));
    assert_eq!(
        &fields[9..],
        pairs(&[
            ("x-key", "v"),
            ("authorization", "Bearer t"),
            ("trace-bin", "AQIDBA")
        ])
    );
}

#[test]
fn reserved_metadata_is_not_forwarded() {
    let plain = decode_block(&request_headers(&target(), "ua", false, &[]));
    let metadata = pairs(&[
        ("user-agent", "mine"),
        ("content-type", "text/plain"),
        ("te", "x"),
        ("grpc-timeout", "1S"),
        ("grpc-encoding", "br"),
        ("grpc-accept-encoding", "br"),
        ("x-key", "v"),
    ]);
    let fields = decode_block(&request_headers(&target(), "ua", false, &metadata));
    assert_eq!(&fields[..plain.len()], plain);
    assert_eq!(&fields[plain.len()..], pairs(&[("x-key", "v")]));
}

#[test]
fn credentials_are_never_indexed() {
    let block = request_headers(
        &target(),
        "ua",
        false,
        &pairs(&[("authorization", "x"), ("x-k", "y")]),
    );
    // 0x1f is the never-indexed prefix (0001xxxx) with the literal name that follows it.
    let needle: Vec<u8> = [&[0x10, 13][..], b"authorization"].concat();
    assert!(block.windows(needle.len()).any(|w| w == needle.as_slice()));
    let plain: Vec<u8> = [&[0x00, 3][..], b"x-k"].concat();
    assert!(block.windows(plain.len()).any(|w| w == plain.as_slice()));
}

#[test]
fn timeouts_use_the_finest_unit_with_at_most_eight_digits() {
    for (duration, expected) in [
        (Duration::from_nanos(1), "1n"),
        (Duration::from_millis(50), "50000000n"),
        (Duration::from_millis(100), "100000u"),
        (Duration::from_secs(10), "10000000u"),
        (Duration::from_secs(99), "99000000u"),
        (Duration::from_secs(200), "200000m"),
        (Duration::from_secs(100_000), "100000S"),
        (Duration::from_secs(100_000_000), "1666667M"),
        (Duration::from_secs(10_000_000_000), "2777778H"),
        (Duration::from_nanos(100_000_001), "100001u"),
    ] {
        assert_eq!(grpc_timeout(duration), expected, "{duration:?}");
    }
    assert_eq!(grpc_timeout(Duration::MAX), "99999999H");
}

fn response(fields: &[(&str, &str)], body: &[u8]) -> Response {
    Response {
        fields: fields
            .iter()
            .map(|&(n, v)| (n.as_bytes().to_vec(), v.as_bytes().to_vec()))
            .collect(),
        body: body.to_vec(),
    }
}

const GRPC: &[(&str, &str)] = &[(":status", "200"), ("content-type", "application/grpc")];

fn with<'a>(extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    GRPC.iter().chain(extra).copied().collect()
}

#[test]
fn an_ok_status_returns_the_message() {
    let ok = response(&with(&[("grpc-status", "0")]), b"\0\0\0\0\x03abc");
    assert_eq!(interpret(ok), Ok(b"abc".to_vec()));
    assert_eq!(
        interpret(response(&with(&[("grpc-status", "0")]), b"")),
        Ok(vec![])
    );
    assert_eq!(
        interpret(response(&with(&[("grpc-status", "0")]), b"\0\0\0\0\0")),
        Ok(vec![])
    );
}

#[test]
fn a_failed_status_carries_code_message_and_retry_delay() {
    let delay = [0x0a, 0x04, 0x08, 0x02, 0x10, 0x00]; // RetryInfo{retry_delay{seconds: 2}}
    let encoded = base64_unpadded(&delay);
    let trailers = [
        ("grpc-status", "8"),
        ("grpc-message", "slow%20down"),
        ("google.rpc.retryinfo-bin", encoded.as_str()),
    ];
    let status = interpret(response(&with(&trailers), b"")).unwrap_err();
    assert_eq!(
        status,
        Status {
            code: Code::ResourceExhausted,
            message: "slow down".to_owned(),
            retry_delay: Some(Duration::from_secs(2))
        }
    );
}

#[test]
fn a_trailers_only_response_is_read_like_trailers() {
    let status = interpret(response(
        &with(&[("grpc-status", "14"), ("grpc-message", "down")]),
        b"",
    ))
    .unwrap_err();
    assert_eq!(
        (status.code, status.message.as_str()),
        (Code::Unavailable, "down")
    );
}

#[test]
fn a_missing_or_malformed_grpc_status_is_unknown() {
    assert_eq!(
        interpret(response(GRPC, b"")).unwrap_err().code,
        Code::Unknown
    );
    assert_eq!(
        interpret(response(&with(&[("grpc-status", "x")]), b""))
            .unwrap_err()
            .code,
        Code::Unknown
    );
    assert_eq!(
        interpret(response(&with(&[("grpc-status", "99")]), b""))
            .unwrap_err()
            .code,
        Code::Unknown
    );
}

#[test]
fn a_response_that_is_not_grpc_maps_the_http_status() {
    for (http, code) in [
        ("400", Code::Internal),
        ("401", Code::Unauthenticated),
        ("403", Code::PermissionDenied),
        ("404", Code::Unimplemented),
        ("429", Code::Unavailable),
        ("502", Code::Unavailable),
        ("503", Code::Unavailable),
        ("504", Code::Unavailable),
        ("500", Code::Unknown),
        ("200", Code::Unknown),
    ] {
        let page = response(
            &[(":status", http), ("content-type", "text/html")],
            b"<html>",
        );
        assert_eq!(interpret(page).unwrap_err().code, code, "{http}");
    }
    assert_eq!(
        interpret(response(&[], b"")).unwrap_err().code,
        Code::Unknown
    );
}

#[test]
fn malformed_messages_are_internal_errors() {
    for body in [
        &b"\0\0\0"[..],
        b"\0\0\0\0\x05abc",
        b"\0\0\0\0\x01ab",
        b"\x01\0\0\0\x01x",
    ] {
        let status = interpret(response(&with(&[("grpc-status", "0")]), body)).unwrap_err();
        assert_eq!(status.code, Code::Internal, "{body:?}");
    }
}

#[test]
fn transport_failures_map_to_grpc_codes() {
    let timeout = || io::Error::from(io::ErrorKind::TimedOut);
    assert_eq!(
        status_of(CallError::Io(timeout())).code,
        Code::DeadlineExceeded
    );
    assert_eq!(
        status_of(CallError::Io(io::ErrorKind::ConnectionReset.into())).code,
        Code::Unavailable
    );
    assert_eq!(status_of(CallError::Closed).code, Code::Unavailable);
    for (error, code) in [
        (H2Error::Unprocessed(ErrorCode::NO_ERROR), Code::Unavailable),
        (H2Error::TooLarge("response body"), Code::ResourceExhausted),
        (H2Error::Reset(ErrorCode::REFUSED_STREAM), Code::Unavailable),
        (H2Error::Reset(ErrorCode::CANCEL), Code::Cancelled),
        (
            H2Error::Reset(ErrorCode::ENHANCE_YOUR_CALM),
            Code::ResourceExhausted,
        ),
        (
            H2Error::Reset(ErrorCode::FLOW_CONTROL_ERROR),
            Code::ResourceExhausted,
        ),
        (
            H2Error::Reset(ErrorCode::INADEQUATE_SECURITY),
            Code::PermissionDenied,
        ),
        (H2Error::Reset(ErrorCode::NO_ERROR), Code::Internal),
        (H2Error::Reset(ErrorCode::PROTOCOL_ERROR), Code::Internal),
        (H2Error::Reset(ErrorCode(0x77)), Code::Unknown),
        (
            H2Error::Violation(super::super::frame::Violation::new(
                ErrorCode::PROTOCOL_ERROR,
                "x",
            )),
            Code::Unavailable,
        ),
    ] {
        assert_eq!(status_of(CallError::Http2(error)).code, code);
    }
}

#[test]
fn only_failures_that_a_stale_connection_explains_are_replayed() {
    assert!(CallError::Closed.is_stale_connection());
    assert!(CallError::Io(io::ErrorKind::BrokenPipe.into()).is_stale_connection());
    assert!(CallError::Http2(H2Error::Unprocessed(ErrorCode::NO_ERROR)).is_stale_connection());
    assert!(CallError::Http2(H2Error::Reset(ErrorCode::REFUSED_STREAM)).is_stale_connection());
    assert!(!CallError::Io(io::ErrorKind::TimedOut.into()).is_stale_connection());
    assert!(!CallError::Http2(H2Error::Reset(ErrorCode::CANCEL)).is_stale_connection());
    assert!(!CallError::Http2(H2Error::TooLarge("x")).is_stale_connection());
}

#[test]
fn base64_without_padding_matches_the_rfc_vectors() {
    for (plain, encoded) in [
        ("", ""),
        ("f", "Zg"),
        ("fo", "Zm8"),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg"),
        ("fooba", "Zm9vYmE"),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(base64_unpadded(plain.as_bytes()), encoded);
    }
}
