use super::*;
use crate::grpc::hpack::encoder::{put_literal, Name};

const HEADERS_KIND: u8 = 1;
const DATA_KIND: u8 = 0;
const END_STREAM: u8 = 1;
const END_HEADERS: u8 = 4;

/// A frame as the server would send it.
fn raw(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_be_bytes()[1..].to_vec();
    out.extend_from_slice(&[kind, flags]);
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn block(fields: &[(&str, &str)]) -> Vec<u8> {
    let mut block = Vec::new();
    for (name, value) in fields {
        put_literal(
            &mut block,
            Name::Literal(name.as_bytes()),
            value.as_bytes(),
            false,
        );
    }
    block
}

fn headers(stream: u32, end_stream: bool, fields: &[(&str, &str)]) -> Vec<u8> {
    raw(
        HEADERS_KIND,
        END_HEADERS | u8::from(end_stream),
        stream,
        &block(fields),
    )
}

fn data(stream: u32, end_stream: bool, payload: &[u8]) -> Vec<u8> {
    raw(DATA_KIND, u8::from(end_stream), stream, payload)
}

fn settings(entries: &[(u16, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    frame::put_settings(&mut out, entries);
    out
}

fn window_update(stream: u32, increment: u32) -> Vec<u8> {
    let mut out = Vec::new();
    frame::put_window_update(&mut out, stream, increment);
    out
}

fn goaway(last_stream: u32) -> Vec<u8> {
    let mut payload = last_stream.to_be_bytes().to_vec();
    payload.extend_from_slice(&[0; 4]);
    raw(7, 0, 0, &payload)
}

fn rst_stream(stream: u32, code: ErrorCode) -> Vec<u8> {
    let mut out = Vec::new();
    frame::put_rst_stream(&mut out, stream, code);
    out
}

const OK_HEAD: &[(&str, &str)] = &[(":status", "200"), ("content-type", "application/grpc")];
const OK_TRAILERS: &[(&str, &str)] = &[("grpc-status", "0")];

/// A complete, successful response on `stream`.
fn ok_response(stream: u32, body: &[u8]) -> Vec<u8> {
    [
        headers(stream, false, OK_HEAD),
        data(stream, false, body),
        headers(stream, true, OK_TRAILERS),
    ]
    .concat()
}

type ClientFrame = (u8, u8, u32, Vec<u8>);

/// What the client wrote: `(kind, flags, stream, payload)` of each frame after the preface.
fn client_frames(mut bytes: &[u8]) -> Vec<ClientFrame> {
    if let Some(rest) = bytes.strip_prefix(&frame::PREFACE[..]) {
        bytes = rest;
    }
    let mut frames = Vec::new();
    while !bytes.is_empty() {
        let header = FrameHeader::parse(bytes).unwrap();
        let end = HEADER_LEN + header.len;
        frames.push((
            header.kind,
            header.flags,
            header.stream,
            bytes[HEADER_LEN..end].to_vec(),
        ));
        bytes = &bytes[end..];
    }
    frames
}

fn transmit(conn: &mut Connection, body: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    conn.poll_transmit(body, &mut buf);
    buf
}

fn data_bytes(frames: &[ClientFrame]) -> usize {
    frames
        .iter()
        .filter(|f| f.0 == DATA_KIND)
        .map(|f| f.3.len())
        .sum()
}

fn started(body: &[u8]) -> (Connection, Vec<ClientFrame>) {
    let mut conn = Connection::new();
    conn.start_call(b"\x82").unwrap();
    let first = client_frames(&transmit(&mut conn, body));
    (conn, first)
}

fn field<'a>(response: &'a Response, name: &str) -> Option<&'a [u8]> {
    response
        .fields
        .iter()
        .find(|(n, _)| n == name.as_bytes())
        .map(|(_, v)| v.as_slice())
}

#[test]
fn the_first_bytes_are_the_preface_and_settings_without_push() {
    let mut conn = Connection::new();
    let out = transmit(&mut conn, &[]);
    assert!(out.starts_with(frame::PREFACE));
    let frames = client_frames(&out);
    assert_eq!(frames.len(), 1);
    assert_eq!((frames[0].0, frames[0].2), (4, 0));
    let payload = &frames[0].3;
    assert_eq!(&payload[..6], [0, 2, 0, 0, 0, 0], "ENABLE_PUSH = 0");
    assert_eq!(
        u16::from_be_bytes([payload[6], payload[7]]),
        6,
        "MAX_HEADER_LIST_SIZE"
    );
}

#[test]
fn a_unary_call_sends_headers_then_the_whole_body_with_end_stream() {
    let (_, frames) = started(b"hello");
    let kinds: Vec<_> = frames.iter().map(|f| (f.0, f.1, f.2)).collect();
    assert_eq!(
        kinds,
        [
            (4, 0, 0),
            (HEADERS_KIND, END_HEADERS, 1),
            (DATA_KIND, END_STREAM, 1)
        ]
    );
    assert_eq!(frames[2].3, b"hello");
}

#[test]
fn a_response_yields_headers_body_and_trailers() {
    let (mut conn, _) = started(b"x");
    conn.receive(&settings(&[])).unwrap();
    conn.receive(&ok_response(1, b"\0\0\0\0\0")).unwrap();
    let response = conn.take_outcome().unwrap().unwrap();
    assert_eq!(field(&response, ":status"), Some(&b"200"[..]));
    assert_eq!(field(&response, "grpc-status"), Some(&b"0"[..]));
    assert_eq!(response.body, b"\0\0\0\0\0");
    assert!(conn.take_outcome().is_none());
    assert!(conn.is_reusable());
}

#[test]
fn settings_and_ping_are_acknowledged() {
    let (mut conn, _) = started(b"x");
    conn.receive(&settings(&[(3, 100)])).unwrap();
    conn.receive(&raw(6, 0, 0, b"pingpong")).unwrap();
    conn.receive(&raw(6, 1, 0, b"ackackac")).unwrap();
    let frames = client_frames(&transmit(&mut conn, b"x"));
    assert_eq!(frames, [(4, 1, 0, vec![]), (6, 1, 0, b"pingpong".to_vec())]);
}

#[test]
fn bytes_may_arrive_in_any_chunking() {
    let stream = [
        settings(&[(4, 70_000)]),
        raw(6, 0, 0, b"12345678"),
        ok_response(1, b"\0\0\0\0\x02hi"),
    ]
    .concat();
    let whole = {
        let (mut conn, _) = started(b"x");
        conn.receive(&stream).unwrap();
        (
            conn.take_outcome().unwrap().unwrap(),
            transmit(&mut conn, b"x"),
        )
    };
    for chunk in [1, 2, 3, 7, 10, 64] {
        let (mut conn, _) = started(b"x");
        for part in stream.chunks(chunk) {
            conn.receive(part).unwrap();
        }
        assert_eq!(
            (
                conn.take_outcome().unwrap().unwrap(),
                transmit(&mut conn, b"x")
            ),
            whole,
            "{chunk}"
        );
    }
}

/// The data frames sent so far, and whether the last carried END_STREAM.
fn sent(conn: &mut Connection, body: &[u8]) -> (usize, bool, Vec<ClientFrame>) {
    let frames = client_frames(&transmit(conn, body));
    let ended = frames
        .iter()
        .any(|f| f.0 == DATA_KIND && f.1 & END_STREAM != 0);
    (data_bytes(&frames), ended, frames)
}

#[test]
fn a_body_larger_than_the_windows_waits_for_window_updates() {
    let body = vec![7u8; 200_000];
    let (mut conn, first) = started(&body);
    assert_eq!(data_bytes(&first), 65_535);
    assert!(first
        .iter()
        .filter(|f| f.0 == DATA_KIND)
        .all(|f| f.3.len() <= 16_384));
    assert_eq!(sent(&mut conn, &body).0, 0, "nothing more without credit");

    conn.receive(&window_update(0, 100_000)).unwrap();
    assert_eq!(
        sent(&mut conn, &body).0,
        0,
        "the stream window is still empty"
    );

    conn.receive(&window_update(1, 70_000)).unwrap();
    let (n, ended, _) = sent(&mut conn, &body);
    assert_eq!((n, ended), (70_000, false), "the stream window limits");

    conn.receive(&window_update(1, 100_000)).unwrap();
    conn.receive(&window_update(0, 100_000)).unwrap();
    let (n, ended, frames) = sent(&mut conn, &body);
    assert_eq!((n, ended), (200_000 - 65_535 - 70_000, true));
    let last = frames.iter().rev().find(|f| f.0 == DATA_KIND).unwrap();
    assert_eq!(last.1, END_STREAM);
    assert!(frames
        .iter()
        .filter(|f| f.0 == DATA_KIND)
        .rev()
        .skip(1)
        .all(|f| f.1 == 0));
}

#[test]
fn the_connection_window_is_shared_by_consecutive_calls() {
    let body = vec![1u8; 40_000];
    let (mut conn, first) = started(&body);
    assert_eq!(data_bytes(&first), 40_000);
    conn.receive(&ok_response(1, &[])).unwrap();
    conn.take_outcome().unwrap().unwrap();
    conn.start_call(b"\x82").unwrap();
    assert_eq!(sent(&mut conn, &body).0, 65_535 - 40_000);
    conn.receive(&window_update(0, 14_465)).unwrap();
    let (n, ended, _) = sent(&mut conn, &body);
    assert_eq!((n, ended), (14_465, true));
}

#[test]
fn server_settings_move_the_window_of_the_open_stream() {
    let body = vec![1u8; 20_000];
    let mut conn = Connection::new();
    conn.start_call(b"\x82").unwrap();
    conn.receive(&settings(&[(4, 1_000)])).unwrap();
    assert_eq!(sent(&mut conn, &body).0, 1_000);
    conn.receive(&settings(&[(4, 5_000)])).unwrap();
    assert_eq!(sent(&mut conn, &body).0, 4_000);
    // Lowering the setting below what was sent leaves a negative window...
    conn.receive(&settings(&[(4, 100)])).unwrap();
    conn.receive(&window_update(1, 4_900)).unwrap();
    assert_eq!(sent(&mut conn, &body).0, 0);
    // ...which must be refilled before anything more is sent.
    conn.receive(&window_update(1, 150)).unwrap();
    assert_eq!(sent(&mut conn, &body).0, 150);
}

#[test]
fn an_early_response_stops_the_request_with_rst_stream() {
    let body = vec![1u8; 100_000];
    let (mut conn, _) = started(&body);
    conn.receive(&headers(
        1,
        true,
        &[
            (":status", "200"),
            ("content-type", "application/grpc"),
            ("grpc-status", "8"),
        ],
    ))
    .unwrap();
    let response = conn.take_outcome().unwrap().unwrap();
    assert_eq!(field(&response, "grpc-status"), Some(&b"8"[..]));
    conn.receive(&window_update(0, 100_000)).unwrap();
    let frames = client_frames(&transmit(&mut conn, &body));
    assert_eq!(
        frames,
        [(3, 0, 1, vec![0, 0, 0, 0])],
        "RST_STREAM(NO_ERROR), no more DATA"
    );
    assert!(conn.is_reusable());
}

#[test]
fn goaway_before_the_stream_makes_the_call_unprocessed() {
    let (mut conn, _) = started(b"x");
    conn.receive(&goaway(0)).unwrap();
    assert_eq!(
        conn.take_outcome(),
        Some(Err(Error::Unprocessed(ErrorCode::NO_ERROR)))
    );
    assert!(!conn.is_reusable());
}

#[test]
fn goaway_after_the_stream_lets_the_call_finish_but_ends_reuse() {
    let (mut conn, _) = started(b"x");
    conn.receive(&goaway(1)).unwrap();
    assert!(conn.take_outcome().is_none());
    conn.receive(&ok_response(1, &[])).unwrap();
    assert!(conn.take_outcome().unwrap().is_ok());
    assert!(!conn.is_reusable());
    assert_eq!(
        conn.start_call(b"\x82"),
        Err(Error::Unprocessed(ErrorCode::REFUSED_STREAM))
    );
}

#[test]
fn rst_stream_fails_the_call_and_late_frames_are_ignored() {
    let (mut conn, _) = started(b"x");
    conn.receive(&rst_stream(1, ErrorCode::REFUSED_STREAM))
        .unwrap();
    assert_eq!(
        conn.take_outcome(),
        Some(Err(Error::Reset(ErrorCode::REFUSED_STREAM)))
    );
    conn.receive(
        &[
            data(1, false, b"late"),
            window_update(1, 5),
            rst_stream(1, ErrorCode::CANCEL),
        ]
        .concat(),
    )
    .unwrap();
    assert!(conn.take_outcome().is_none());
    assert!(conn.is_reusable());
}

#[test]
fn rst_stream_after_a_complete_response_is_ignored() {
    let (mut conn, _) = started(b"x");
    conn.receive(&[ok_response(1, &[]), rst_stream(1, ErrorCode::NO_ERROR)].concat())
        .unwrap();
    assert!(conn.take_outcome().unwrap().is_ok());
}

#[test]
fn a_header_block_may_be_split_over_continuation_frames() {
    let (mut conn, _) = started(b"x");
    let full = block(&[
        (":status", "200"),
        ("content-type", "application/grpc"),
        ("x-split", "yes"),
    ]);
    let (a, b) = full.split_at(7);
    let (b, c) = b.split_at(9);
    conn.receive(&raw(HEADERS_KIND, 0, 1, a)).unwrap();
    conn.receive(&raw(9, 0, 1, b)).unwrap();
    conn.receive(&raw(9, END_HEADERS, 1, c)).unwrap();
    conn.receive(&headers(1, true, OK_TRAILERS)).unwrap();
    let response = conn.take_outcome().unwrap().unwrap();
    assert_eq!(field(&response, "x-split"), Some(&b"yes"[..]));
}

#[test]
fn informational_responses_are_dropped() {
    let (mut conn, _) = started(b"x");
    conn.receive(&headers(1, false, &[(":status", "103"), ("link", "</a>")]))
        .unwrap();
    conn.receive(&ok_response(1, &[])).unwrap();
    let response = conn.take_outcome().unwrap().unwrap();
    assert!(field(&response, "link").is_none());
    assert_eq!(field(&response, ":status"), Some(&b"200"[..]));
}

#[test]
fn the_hpack_table_survives_calls_and_follows_headers_of_closed_streams() {
    let (mut conn, _) = started(b"x");
    // Incremental indexing of `x-a: 1` (index 62) in the response headers.
    let indexed = {
        let mut b = block(OK_HEAD);
        b.extend_from_slice(&[0x40, 3, b'x', b'-', b'a', 1, b'1']);
        raw(HEADERS_KIND, END_HEADERS, 1, &b)
    };
    conn.receive(&[indexed, headers(1, true, OK_TRAILERS)].concat())
        .unwrap();
    conn.take_outcome().unwrap().unwrap();
    // A late HEADERS on the closed stream still has to be decoded: it inserts `late: v`.
    let late = raw(
        HEADERS_KIND,
        END_HEADERS,
        1,
        &[0x40, 4, b'l', b'a', b't', b'e', 1, b'v'],
    );
    conn.receive(&late).unwrap();
    conn.start_call(b"\x82").unwrap();
    let mut second = block(OK_HEAD);
    second.extend_from_slice(&[0xbe, 0xbf]); // `late: v`, then `x-a: 1`
    conn.receive(
        &[
            raw(HEADERS_KIND, END_HEADERS, 3, &second),
            headers(3, true, OK_TRAILERS),
        ]
        .concat(),
    )
    .unwrap();
    let response = conn.take_outcome().unwrap().unwrap();
    assert_eq!(field(&response, "late"), Some(&b"v"[..]));
    assert_eq!(field(&response, "x-a"), Some(&b"1"[..]));
}

#[test]
fn data_is_returned_to_the_peer_in_window_updates() {
    let (mut conn, _) = started(b"x");
    conn.receive(&headers(1, false, OK_HEAD)).unwrap();
    for _ in 0..4 {
        conn.receive(&data(1, false, &[0; 16_384])).unwrap();
    }
    let frames = client_frames(&transmit(&mut conn, b"x"));
    let updates: Vec<_> = frames
        .iter()
        .filter(|f| f.0 == 8)
        .map(|f| (f.2, f.3.clone()))
        .collect();
    let credit = 2u32 * 16_384;
    assert_eq!(
        updates,
        [
            (0, credit.to_be_bytes().to_vec()),
            (1, credit.to_be_bytes().to_vec()),
            (0, credit.to_be_bytes().to_vec()),
            (1, credit.to_be_bytes().to_vec())
        ]
    );
}

#[test]
fn the_response_body_is_bounded() {
    let (mut conn, _) = started(b"x");
    conn.receive(&headers(1, false, OK_HEAD)).unwrap();
    let chunk = data(1, false, &[0; 16_384]);
    for _ in 0..MAX_RESPONSE_BODY / 16_384 {
        conn.receive(&chunk).unwrap();
    }
    assert_eq!(conn.receive(&chunk), Err(Error::TooLarge("response body")));
}

#[test]
fn a_header_block_is_bounded() {
    let (mut conn, _) = started(b"x");
    conn.receive(&raw(HEADERS_KIND, 0, 1, &[0; 16_384]))
        .unwrap();
    for _ in 0..3 {
        conn.receive(&raw(9, 0, 1, &[0; 16_384])).unwrap();
    }
    assert_eq!(
        conn.receive(&raw(9, 0, 1, &[0; 16_384])),
        Err(Error::TooLarge("header block"))
    );
}

#[test]
fn protocol_violations_are_errors() {
    let cases: Vec<(&str, Vec<u8>, ErrorCode)> = vec![
        (
            "oversized frame",
            raw(DATA_KIND, 0, 1, &vec![0; 16_385]),
            ErrorCode::FRAME_SIZE_ERROR,
        ),
        (
            "DATA on an idle stream",
            data(3, false, b"x"),
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            "DATA before the response headers",
            data(1, false, b"x"),
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            "HEADERS on an even stream",
            headers(2, false, OK_HEAD),
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            "RST_STREAM on an idle stream",
            rst_stream(5, ErrorCode::CANCEL),
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            "WINDOW_UPDATE on an idle stream",
            window_update(7, 1),
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            "connection window above 2^31-1",
            [window_update(0, 0x7fff_ffff), window_update(0, 1)].concat(),
            ErrorCode::FLOW_CONTROL_ERROR,
        ),
        (
            "stream window above 2^31-1",
            [window_update(1, 0x7fff_ffff), window_update(1, 1)].concat(),
            ErrorCode::FLOW_CONTROL_ERROR,
        ),
        (
            "INITIAL_WINDOW_SIZE above 2^31-1",
            settings(&[(4, 0x8000_0000)]),
            ErrorCode::FLOW_CONTROL_ERROR,
        ),
        (
            "MAX_FRAME_SIZE below 16384",
            settings(&[(5, 100)]),
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            "ENABLE_PUSH 2",
            settings(&[(2, 2)]),
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            "PUSH_PROMISE",
            raw(5, END_HEADERS, 1, &[0, 0, 0, 2]),
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            "CONTINUATION without HEADERS",
            raw(9, END_HEADERS, 1, &[]),
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            "trailers without END_STREAM",
            [headers(1, false, OK_HEAD), headers(1, false, OK_TRAILERS)].concat(),
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            "informational with END_STREAM",
            headers(1, true, &[(":status", "100")]),
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            "frame inside a header block",
            [raw(HEADERS_KIND, 0, 1, &[]), data(1, false, b"x")].concat(),
            ErrorCode::PROTOCOL_ERROR,
        ),
    ];
    for (what, bytes, code) in cases {
        let (mut conn, _) = started(&vec![0; 100_000]);
        match conn.receive(&bytes) {
            Err(Error::Violation(violation)) => assert_eq!(violation.code, code, "{what}"),
            other => panic!("{what}: {other:?}"),
        }
    }
}

#[test]
fn an_invalid_header_block_is_a_compression_error() {
    let (mut conn, _) = started(b"x");
    let result = conn.receive(&raw(HEADERS_KIND, END_HEADERS, 1, &[0xbe]));
    assert_eq!(result, Err(Error::Compression(HpackError::InvalidIndex)));
}

#[test]
fn a_server_that_allows_no_streams_refuses_the_call() {
    let mut conn = Connection::new();
    conn.receive(&settings(&[(3, 0)])).unwrap();
    assert_eq!(
        conn.start_call(b"\x82"),
        Err(Error::Unprocessed(ErrorCode::REFUSED_STREAM))
    );
}

#[test]
fn exhausted_stream_ids_end_reuse() {
    let mut conn = Connection::new();
    conn.next_stream = MAX_STREAM_ID;
    assert!(conn.is_reusable());
    conn.start_call(b"\x82").unwrap();
    conn.receive(&ok_response(MAX_STREAM_ID, &[])).unwrap();
    assert!(!conn.is_reusable());
}

/// Deterministic mutation of a whole server conversation: nothing may panic, whatever the
/// connection does with the bytes.
#[test]
fn pseudo_random_server_bytes_never_panic() {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let script = [
        settings(&[(3, 10), (4, 70_000), (5, 16_384)]),
        window_update(0, 1 << 20),
        raw(6, 0, 0, b"12345678"),
        headers(1, false, OK_HEAD),
        data(1, false, &[1; 300]),
        window_update(1, 99),
        headers(1, true, OK_TRAILERS),
        goaway(1),
        rst_stream(1, ErrorCode::NO_ERROR),
    ]
    .concat();
    let (mut errors, mut outcomes) = (0, 0);
    for _ in 0..20_000 {
        let mut bytes = script.clone();
        for _ in 0..1 + next() % 5 {
            let at = (next() % bytes.len() as u64) as usize;
            match next() % 3 {
                0 => bytes[at] ^= 1 << (next() % 8),
                1 => bytes[at] = next() as u8,
                _ => bytes.truncate(at.max(1)),
            }
        }
        let (mut conn, _) = started(&[9; 70_000]);
        for part in bytes.chunks(1 + (next() % 40) as usize) {
            if conn.receive(part).is_err() {
                errors += 1;
                break;
            }
            let mut out = Vec::new();
            conn.poll_transmit(&[9; 70_000], &mut out);
        }
        outcomes += usize::from(conn.take_outcome().is_some());
    }
    assert!(
        errors > 1_000 && outcomes > 1_000,
        "{errors} errors, {outcomes} outcomes"
    );
}
