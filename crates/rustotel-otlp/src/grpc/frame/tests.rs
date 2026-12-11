use super::*;

fn raw(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    put_header(&mut out, payload.len(), kind, flags, stream);
    out.extend_from_slice(payload);
    out
}

fn parse(bytes: &[u8]) -> Result<Frame<'_>, Violation> {
    let header = FrameHeader::parse(bytes).unwrap();
    assert_eq!(header.len, bytes.len() - HEADER_LEN);
    Frame::parse(header, &bytes[HEADER_LEN..])
}

#[test]
fn header_fields_are_big_endian_and_the_reserved_bit_is_ignored() {
    let bytes = [0x00, 0x01, 0x02, 0x04, 0x05, 0x80, 0x00, 0x00, 0x07, 0xff];
    assert_eq!(
        FrameHeader::parse(&bytes),
        Some(FrameHeader {
            len: 0x102,
            kind: 4,
            flags: 5,
            stream: 7
        })
    );
    assert_eq!(FrameHeader::parse(&bytes[..8]), None);
}

#[test]
fn writers_produce_what_the_parser_reads() {
    let mut out = Vec::new();
    put_settings(&mut out, &[(2, 0), (6, 65_536)]);
    assert_eq!(
        parse(&out),
        Ok(Frame::Settings {
            ack: false,
            entries: vec![(2, 0), (6, 65_536)]
        })
    );
    out.clear();
    put_settings_ack(&mut out);
    assert_eq!(
        parse(&out),
        Ok(Frame::Settings {
            ack: true,
            entries: vec![]
        })
    );
    out.clear();
    put_ping_ack(&mut out, *b"12345678");
    assert_eq!(
        parse(&out),
        Ok(Frame::Ping {
            ack: true,
            data: *b"12345678"
        })
    );
    out.clear();
    put_window_update(&mut out, 3, 99);
    assert_eq!(
        parse(&out),
        Ok(Frame::WindowUpdate {
            stream: 3,
            increment: 99
        })
    );
    out.clear();
    put_rst_stream(&mut out, 5, ErrorCode::CANCEL);
    assert_eq!(
        parse(&out),
        Ok(Frame::RstStream {
            stream: 5,
            code: ErrorCode::CANCEL
        })
    );
    out.clear();
    put_data(&mut out, 1, b"abc", true);
    assert_eq!(
        parse(&out),
        Ok(Frame::Data {
            stream: 1,
            end_stream: true,
            data: b"abc",
            flow_len: 3
        })
    );
}

#[test]
fn padding_is_stripped_but_still_counts_for_flow_control() {
    let frame = raw(DATA, PADDED, 1, &[2, b'h', b'i', 0, 0]);
    assert_eq!(
        parse(&frame),
        Ok(Frame::Data {
            stream: 1,
            end_stream: false,
            data: b"hi",
            flow_len: 5
        })
    );
    assert!(parse(&raw(DATA, PADDED, 1, &[4, b'h', b'i'])).is_err());
    assert!(parse(&raw(DATA, PADDED, 1, &[])).is_err());
}

#[test]
fn headers_skip_padding_and_priority_fields() {
    let payload = [1, 0, 0, 0, 7, 9, b'b', b'l', b'o', b'c', b'k', 0];
    let frame = raw(HEADERS, PADDED | PRIORITY | END_HEADERS, 1, &payload);
    assert_eq!(
        parse(&frame),
        Ok(Frame::Headers {
            stream: 1,
            end_stream: false,
            end_headers: true,
            block: b"block"
        })
    );
    assert!(parse(&raw(HEADERS, PRIORITY, 1, &[0, 0, 0])).is_err());
}

#[test]
fn goaway_carries_the_last_stream_and_the_code() {
    let mut payload = 7u32.to_be_bytes().to_vec();
    payload.extend_from_slice(&11u32.to_be_bytes());
    payload.extend_from_slice(b"debug data");
    assert_eq!(
        parse(&raw(GOAWAY, 0, 0, &payload)),
        Ok(Frame::GoAway {
            last_stream: 7,
            code: ErrorCode::ENHANCE_YOUR_CALM
        })
    );
}

#[test]
fn malformed_frames_are_violations() {
    let cases = [
        ("DATA on stream 0", raw(DATA, 0, 0, b"x")),
        ("HEADERS on stream 0", raw(HEADERS, END_HEADERS, 0, b"x")),
        ("SETTINGS on a stream", raw(SETTINGS, 0, 1, &[])),
        ("SETTINGS length", raw(SETTINGS, 0, 0, &[0; 7])),
        ("SETTINGS ACK payload", raw(SETTINGS, ACK, 0, &[0; 6])),
        ("PING length", raw(PING, 0, 0, &[0; 7])),
        ("PING on a stream", raw(PING, 0, 1, &[0; 8])),
        ("GOAWAY length", raw(GOAWAY, 0, 0, &[0; 7])),
        ("RST_STREAM length", raw(RST_STREAM, 0, 1, &[0; 3])),
        ("WINDOW_UPDATE length", raw(WINDOW_UPDATE, 0, 0, &[0; 5])),
        ("WINDOW_UPDATE of 0", raw(WINDOW_UPDATE, 0, 1, &[0; 4])),
        (
            "PUSH_PROMISE",
            raw(PUSH_PROMISE, END_HEADERS, 1, &[0, 0, 0, 2]),
        ),
    ];
    for (what, frame) in cases {
        assert!(parse(&frame).is_err(), "{what}");
    }
}

#[test]
fn priority_and_unknown_frames_are_ignored() {
    assert_eq!(parse(&raw(2, 0, 1, &[0; 5])), Ok(Frame::Ignored));
    assert_eq!(parse(&raw(0xfa, 0xff, 9, b"whatever")), Ok(Frame::Ignored));
}

#[test]
fn window_update_ignores_the_reserved_bit() {
    let frame = raw(WINDOW_UPDATE, 0, 0, &0x8000_0010u32.to_be_bytes());
    assert_eq!(
        parse(&frame),
        Ok(Frame::WindowUpdate {
            stream: 0,
            increment: 16
        })
    );
}

#[test]
fn a_large_header_block_is_split_into_continuations() {
    let block = vec![7u8; 2 * MAX_PAYLOAD + 10];
    let mut out = Vec::new();
    put_headers(&mut out, 3, &block);
    let mut rest = out.as_slice();
    let mut seen = Vec::new();
    while !rest.is_empty() {
        let header = FrameHeader::parse(rest).unwrap();
        seen.push((header.kind, header.flags, header.len, header.stream));
        rest = &rest[HEADER_LEN + header.len..];
    }
    assert_eq!(
        seen,
        [
            (HEADERS, 0, MAX_PAYLOAD, 3),
            (CONTINUATION, 0, MAX_PAYLOAD, 3),
            (CONTINUATION, END_HEADERS, 10, 3)
        ]
    );
}

#[test]
fn an_empty_header_block_still_gets_a_frame() {
    let mut out = Vec::new();
    put_headers(&mut out, 1, &[]);
    assert_eq!(out, raw(HEADERS, END_HEADERS, 1, &[]));
}

#[test]
fn error_codes_display_by_name() {
    assert_eq!(
        ErrorCode::ENHANCE_YOUR_CALM.to_string(),
        "ENHANCE_YOUR_CALM"
    );
    assert_eq!(ErrorCode(0x99).to_string(), "error code 0x99");
}
