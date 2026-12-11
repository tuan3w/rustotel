use super::*;

fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
    out
}

fn field_varint(number: u64, value: u64) -> Vec<u8> {
    [varint(number << 3), varint(value)].concat()
}

fn field_bytes(number: u64, bytes: &[u8]) -> Vec<u8> {
    [
        varint(number << 3 | 2),
        varint(bytes.len() as u64),
        bytes.to_vec(),
    ]
    .concat()
}

/// `google.rpc.RetryInfo{retry_delay: {seconds, nanos}}`.
fn retry_info_message(seconds: u64, nanos: u64) -> Vec<u8> {
    let delay = [field_varint(1, seconds), field_varint(2, nanos)].concat();
    field_bytes(1, &delay)
}

fn base64(bytes: &[u8]) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    for chunk in bytes.chunks(3) {
        let packed =
            chunk.iter().fold(0u32, |acc, &b| acc << 8 | u32::from(b)) << (8 * (3 - chunk.len()));
        for symbol in 0..4 {
            out.push(if symbol <= chunk.len() {
                ALPHABET[(packed >> (18 - 6 * symbol) & 63) as usize]
            } else {
                b'='
            });
        }
    }
    out
}

#[test]
fn codes_round_trip_through_numbers_and_names() {
    for number in 0..=16 {
        let code = Code::from_number(number);
        assert_eq!(code as u32, number);
        assert_eq!(Code::from_name(code.name()), Some(code));
    }
    assert_eq!(Code::from_number(17), Code::Unknown);
    assert_eq!(Code::from_number(u32::MAX), Code::Unknown);
    assert_eq!(
        Code::from_name(" unavailable".trim()),
        Some(Code::Unavailable)
    );
    assert_eq!(Code::from_name("NOPE"), None);
    assert_eq!(Code::Unavailable.to_string(), "StatusCode.UNAVAILABLE");
}

#[test]
fn the_default_retryable_set_is_the_stock_one() {
    let retryable: Vec<_> = (0..=16)
        .map(Code::from_number)
        .filter(|c| CodeSet::RETRYABLE.contains(*c))
        .collect();
    assert_eq!(
        retryable,
        [
            Code::Cancelled,
            Code::DeadlineExceeded,
            Code::ResourceExhausted,
            Code::Aborted,
            Code::OutOfRange,
            Code::Unavailable,
            Code::DataLoss
        ]
    );
    let custom = CodeSet::of(&[Code::Internal]).with(Code::NotFound);
    assert!(custom.contains(Code::Internal) && custom.contains(Code::NotFound));
    assert!(!custom.contains(Code::Unavailable));
}

#[test]
fn grpc_message_is_percent_decoded() {
    assert_eq!(decode_message(b"plain"), "plain");
    assert_eq!(decode_message(b"a%20b%0Ac"), "a b\nc");
    assert_eq!(decode_message(b"%E2%82%AC"), "\u{20ac}");
    assert_eq!(decode_message(b"100%"), "100%");
    assert_eq!(decode_message(b"%zz%4"), "%zz%4");
    assert_eq!(decode_message(b"%FF"), "\u{fffd}");
}

#[test]
fn base64_accepts_padded_and_unpadded_input() {
    for (plain, padded) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(
            base64_decode(padded.as_bytes()).as_deref(),
            Some(plain.as_bytes()),
            "{padded}"
        );
        assert_eq!(
            base64_decode(padded.trim_end_matches('=').as_bytes()).as_deref(),
            Some(plain.as_bytes())
        );
    }
    assert_eq!(base64_decode(b"Zm9v!"), None);
    assert_eq!(base64_decode(b"Z"), None);
}

#[test]
fn retry_info_trailer_gives_the_delay() {
    let trailer = base64(&retry_info_message(2, 500_000_000));
    assert_eq!(
        retry_delay(Some(&trailer)),
        Some(Duration::from_millis(2500))
    );
    // The test of the stock exporter: 200 ms.
    let trailer = base64(&retry_info_message(0, 200_000_000));
    assert_eq!(
        retry_delay(Some(&trailer)),
        Some(Duration::from_millis(200))
    );
}

#[test]
fn a_retry_info_without_a_delay_is_a_zero_delay() {
    // `retry_delay.seconds + retry_delay.nanos / 1.0e9` of an empty message
    assert_eq!(retry_delay(Some(&base64(&[]))), Some(Duration::ZERO));
}

#[test]
fn odd_retry_delays_are_clamped_not_trusted() {
    let negative = base64(&retry_info_message(u64::MAX, 0)); // seconds = -1
    assert_eq!(retry_delay(Some(&negative)), Some(Duration::ZERO));
    let huge = base64(&retry_info_message(i64::MAX as u64, 999_999_999));
    assert_eq!(
        retry_delay(Some(&huge)),
        Some(Duration::from_secs(u64::from(u32::MAX)))
    );
    assert_eq!(retry_delay(Some(b"!!!")), None);
    assert_eq!(retry_delay(None), None);
}

#[test]
fn protobuf_reader_stops_at_malformed_input_and_skips_fixed_width_fields() {
    let fixed = [varint(5 << 3 | 5), vec![0; 4], field_bytes(1, b"after")].concat();
    assert_eq!(bytes_field(&fixed, 1), Some(&b"after"[..]));
    assert_eq!(
        bytes_field(&[0x0a, 0x05, b'x'], 1),
        None,
        "length beyond the buffer"
    );
    assert_eq!(bytes_field(&[0x0b], 1), None, "group wire type");
    assert_eq!(bytes_field(&[0x80; 11], 1), None, "unterminated varint");
}
