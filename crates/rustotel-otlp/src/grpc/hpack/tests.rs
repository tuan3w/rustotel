// Tables and vectors of RFC 7541, Copyright (c) 2015 IETF Trust, used under the Simplified BSD License (text in THIRD-PARTY-NOTICES).
use super::decoder::Decoder;
use super::encoder::{index, put_indexed, put_literal, Name};
use super::table::STATIC;
use super::HpackError;
use crate::grpc::huffman::{self, HuffmanError};

fn hex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

type Headers = Vec<(String, String)>;

fn decode(decoder: &mut Decoder, block: &[u8]) -> Result<Headers, HpackError> {
    let mut headers = Vec::new();
    decoder.decode(block, |name, value| {
        headers.push((
            String::from_utf8_lossy(name).into_owned(),
            String::from_utf8_lossy(value).into_owned(),
        ));
    })?;
    Ok(headers)
}

fn expected(headers: &[(&str, &str)]) -> Headers {
    headers
        .iter()
        .map(|&(n, v)| (n.to_owned(), v.to_owned()))
        .collect()
}

fn decoder() -> Decoder {
    Decoder::new(4096, 16 * 1024)
}

/// Header blocks of one connection with their header list and the dynamic table size after each.
type Sequence = &'static [(&'static str, &'static [(&'static str, &'static str)], usize)];

/// RFC 7541 C.3: consecutive header blocks of one connection.
const C_3: Sequence = &[
    (
        "828684410f7777772e6578616d706c652e636f6d",
        &[
            (":method", "GET"),
            (":scheme", "http"),
            (":path", "/"),
            (":authority", "www.example.com"),
        ],
        57,
    ),
    (
        "828684be58086e6f2d6361636865",
        &[
            (":method", "GET"),
            (":scheme", "http"),
            (":path", "/"),
            (":authority", "www.example.com"),
            ("cache-control", "no-cache"),
        ],
        110,
    ),
    (
        "828785bf400a637573746f6d2d6b65790c637573746f6d2d76616c7565",
        &[
            (":method", "GET"),
            (":scheme", "https"),
            (":path", "/index.html"),
            (":authority", "www.example.com"),
            ("custom-key", "custom-value"),
        ],
        164,
    ),
];

/// RFC 7541 C.4: consecutive header blocks of one connection with the header list and the dynamic table size after each.
const C_4: Sequence = &[
    (
        "828684418cf1e3c2e5f23a6ba0ab90f4ff",
        &[
            (":method", "GET"),
            (":scheme", "http"),
            (":path", "/"),
            (":authority", "www.example.com"),
        ],
        57,
    ),
    (
        "828684be5886a8eb10649cbf",
        &[
            (":method", "GET"),
            (":scheme", "http"),
            (":path", "/"),
            (":authority", "www.example.com"),
            ("cache-control", "no-cache"),
        ],
        110,
    ),
    (
        "828785bf408825a849e95ba97d7f8925a849e95bb8e8b4bf",
        &[
            (":method", "GET"),
            (":scheme", "https"),
            (":path", "/index.html"),
            (":authority", "www.example.com"),
            ("custom-key", "custom-value"),
        ],
        164,
    ),
];

/// RFC 7541 C.5: consecutive header blocks of one connection with the header list and the dynamic table size after each.
const C_5: Sequence = &[
    ("4803333032580770726976617465611d4d6f6e2c203231204f637420323031332032303a31333a323120474d546e1768747470733a2f2f7777772e6578616d706c652e636f6d", &[(":status", "302"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("location", "https://www.example.com")], 222),
    ("4803333037c1c0bf", &[(":status", "307"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("location", "https://www.example.com")], 222),
    ("88c1611d4d6f6e2c203231204f637420323031332032303a31333a323220474d54c05a04677a69707738666f6f3d4153444a4b48514b425a584f5157454f50495541585157454f49553b206d61782d6167653d333630303b2076657273696f6e3d31", &[(":status", "200"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:22 GMT"), ("location", "https://www.example.com"), ("content-encoding", "gzip"), ("set-cookie", "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1")], 215),
];

/// RFC 7541 C.6: consecutive header blocks of one connection with the header list and the dynamic table size after each.
const C_6: Sequence = &[
    ("488264025885aec3771a4b6196d07abe941054d444a8200595040b8166e082a62d1bff6e919d29ad171863c78f0b97c8e9ae82ae43d3", &[(":status", "302"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("location", "https://www.example.com")], 222),
    ("4883640effc1c0bf", &[(":status", "307"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("location", "https://www.example.com")], 222),
    ("88c16196d07abe941054d444a8200595040b8166e084a62d1bffc05a839bd9ab77ad94e7821dd7f2e6c7b335dfdfcd5b3960d5af27087f3672c1ab270fb5291f9587316065c003ed4ee5b1063d5007", &[(":status", "200"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:22 GMT"), ("location", "https://www.example.com"), ("content-encoding", "gzip"), ("set-cookie", "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1")], 215),
];

#[test]
fn rfc7541_appendix_c_sequences() {
    // C.3 and C.4 use the default table size, C.5 and C.6 the 256 bytes that force evictions.
    for (blocks, table_size) in [(C_3, 4096), (C_4, 4096), (C_5, 256), (C_6, 256)] {
        let mut decoder = Decoder::new(table_size, 16 * 1024);
        for &(block, headers, size_after) in blocks {
            assert_eq!(
                decode(&mut decoder, &hex(block)),
                Ok(expected(headers)),
                "{block}"
            );
            assert_eq!(decoder.table_size(), size_after, "{block}");
        }
    }
}

#[test]
fn rfc7541_appendix_c2_single_representations() {
    let mut d = decoder();
    assert_eq!(
        decode(
            &mut d,
            &hex("400a637573746f6d2d6b65790d637573746f6d2d686561646572")
        ),
        Ok(expected(&[("custom-key", "custom-header")]))
    );
    assert_eq!(d.table_size(), 55);
    let mut d = decoder();
    assert_eq!(
        decode(&mut d, &hex("040c2f73616d706c652f70617468")),
        Ok(expected(&[(":path", "/sample/path")]))
    );
    assert_eq!(d.table_size(), 0);
    assert_eq!(
        decode(&mut d, &hex("100870617373776f726406736563726574")),
        Ok(expected(&[("password", "secret")]))
    );
    assert_eq!(d.table_size(), 0);
    assert_eq!(
        decode(&mut d, &hex("82")),
        Ok(expected(&[(":method", "GET")]))
    );
}

#[test]
fn encoder_reproduces_the_rfc_literals() {
    let mut out = Vec::new();
    put_literal(&mut out, Name::Indexed(4), b"/sample/path", false);
    assert_eq!(out, hex("040c2f73616d706c652f70617468"));
    out.clear();
    put_literal(&mut out, Name::Literal(b"password"), b"secret", true);
    assert_eq!(out, hex("100870617373776f726406736563726574"));
    out.clear();
    put_literal(
        &mut out,
        Name::Literal(b"custom-key"),
        b"custom-header",
        false,
    );
    assert_eq!(
        out,
        hex("000a637573746f6d2d6b65790d637573746f6d2d686561646572")
    );
    out.clear();
    put_indexed(&mut out, 2);
    assert_eq!(out, [0x82]);
}

#[test]
fn encoder_indexes_name_the_static_table_entries() {
    let entry = |i: usize| STATIC[i - 1];
    assert_eq!(entry(index::AUTHORITY), (":authority", ""));
    assert_eq!(entry(index::METHOD_POST), (":method", "POST"));
    assert_eq!(entry(index::PATH).0, ":path");
    assert_eq!(entry(index::SCHEME_HTTP), (":scheme", "http"));
    assert_eq!(entry(index::CONTENT_TYPE).0, "content-type");
    assert_eq!(entry(index::USER_AGENT).0, "user-agent");
    assert_eq!(STATIC.len(), 61);
    assert_eq!(STATIC[60].0, "www-authenticate");
}

#[test]
fn string_lengths_round_trip_through_the_integer_coding() {
    // 127 and above take continuation bytes of the 7-bit prefix integer (RFC 7541 section 5.1).
    let mut out = Vec::new();
    put_literal(&mut out, Name::Literal(b"x"), &vec![b'v'; 1337], false);
    assert_eq!(&out[..6], [0x00, 0x01, b'x', 0x7f, 0xba, 0x09]);
    for len in [0, 1, 126, 127, 128, 255, 1337, 16_000] {
        let mut block = Vec::new();
        put_literal(&mut block, Name::Literal(b"x"), &vec![b'v'; len], false);
        let headers = decode(&mut decoder(), &block).unwrap();
        assert_eq!(headers[0].1.len(), len);
    }
}

#[test]
fn newest_entry_is_index_62_and_old_entries_are_evicted() {
    // Two 55-byte entries in a 100-byte table: the second evicts the first.
    let entry = |value: &str| {
        let mut block = vec![0x40, 0x0a];
        block.extend_from_slice(b"custom-key");
        block.push(value.len() as u8);
        block.extend_from_slice(value.as_bytes());
        block
    };
    let mut d = Decoder::new(100, 1024);
    decode(&mut d, &entry("custom-aaaaa")).unwrap();
    decode(&mut d, &entry("custom-bbbbb")).unwrap();
    assert_eq!(d.table_size(), 54);
    assert_eq!(
        decode(&mut d, &[0xbe]),
        Ok(expected(&[("custom-key", "custom-bbbbb")]))
    );
    assert_eq!(decode(&mut d, &[0xbf]), Err(HpackError::InvalidIndex));
}

#[test]
fn an_entry_larger_than_the_table_empties_it() {
    let mut d = Decoder::new(50, 1024);
    let block = hex("400a637573746f6d2d6b65790d637573746f6d2d686561646572");
    assert_eq!(
        decode(&mut d, &block),
        Ok(expected(&[("custom-key", "custom-header")]))
    );
    assert_eq!(d.table_size(), 0);
}

#[test]
fn size_update_to_zero_empties_the_table() {
    let mut d = decoder();
    decode(
        &mut d,
        &hex("400a637573746f6d2d6b65790d637573746f6d2d686561646572"),
    )
    .unwrap();
    assert_eq!(decode(&mut d, &[0x20]), Ok(vec![]));
    assert_eq!(d.table_size(), 0);
    assert_eq!(decode(&mut d, &[0xbe]), Err(HpackError::InvalidIndex));
}

#[test]
fn malformed_blocks_are_rejected() {
    let cases: &[(&[u8], HpackError)] = &[
        (&[0x80], HpackError::InvalidIndex),
        (&[0xbe], HpackError::InvalidIndex),
        (
            &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f],
            HpackError::IntegerOverflow,
        ),
        (
            &[0xff, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00],
            HpackError::IntegerOverflow,
        ),
        (&[0xff], HpackError::Truncated),
        (&[0x41, 0x8c, 0xf1, 0xe3], HpackError::Truncated),
        (&[0x40], HpackError::Truncated),
        (&[0x40, 0x01, b'n'], HpackError::Truncated),
        (&[0x40, 0xff, 0xff, 0xff, 0x7f], HpackError::TooLarge),
        (&[0x3f, 0xe2, 0x1f], HpackError::TableSizeAboveLimit),
        (&[0x82, 0x20], HpackError::LateTableSizeUpdate),
        (
            &[0x40, 0x81, 0x00, 0x00],
            HpackError::Huffman(HuffmanError::Padding),
        ),
        (
            &[0x40, 0x84, 0xff, 0xff, 0xff, 0xff, 0x00],
            HpackError::Huffman(HuffmanError::Eos),
        ),
    ];
    for &(block, error) in cases {
        assert_eq!(decode(&mut decoder(), block), Err(error), "{block:02x?}");
    }
    // 4096 is the largest size the decoder advertised: accepted.
    assert_eq!(decode(&mut decoder(), &[0x3f, 0xe1, 0x1f]), Ok(vec![]));
}

#[test]
fn the_header_list_size_is_bounded() {
    let mut block = Vec::new();
    for _ in 0..3 {
        put_literal(&mut block, Name::Literal(b"name"), &[b'v'; 30], false);
    }
    // name + value + 32 = 66 per field.
    assert_eq!(
        decode(&mut Decoder::new(4096, 198), &block).map(|h| h.len()),
        Ok(3)
    );
    assert_eq!(
        decode(&mut Decoder::new(4096, 197), &block),
        Err(HpackError::TooLarge)
    );
}

#[test]
fn every_truncation_of_a_valid_block_is_handled() {
    let block = hex("828785bf408825a849e95ba97d7f8925a849e95bb8e8b4bf");
    let mut seen_errors = 0;
    for cut in 0..block.len() {
        let mut d = decoder();
        // The dynamic table the block refers to.
        decode(&mut d, &hex("828684418cf1e3c2e5f23a6ba0ab90f4ff")).unwrap();
        seen_errors += usize::from(decode(&mut d, &block[..cut]).is_err());
    }
    assert!(
        seen_errors > 5,
        "truncation inside a field must be an error"
    );
}

/// Deterministic mutation of valid blocks: whatever the bytes, the decoder returns without
/// panicking and keeps its table within the limit.
#[test]
fn pseudo_random_mutations_never_panic_and_stay_bounded() {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let corpus: Vec<Vec<u8>> = [C_3, C_4, C_5, C_6]
        .iter()
        .flat_map(|blocks| blocks.iter().map(|&(block, _, _)| hex(block)))
        .collect();
    let mut accepted = 0;
    for round in 0..60_000 {
        let mut block = corpus[round % corpus.len()].clone();
        for _ in 0..1 + next() % 4 {
            let at = (next() % (block.len() as u64 + 1)) as usize;
            match next() % 4 {
                0 if at < block.len() => block[at] ^= 1 << (next() % 8),
                1 => block.insert(at, next() as u8),
                2 if at < block.len() => block.truncate(at),
                _ if at < block.len() => block[at] = next() as u8,
                _ => {}
            }
        }
        let mut d = Decoder::new(256, 2048);
        decode(&mut d, &hex(C_6[0].0)).unwrap();
        accepted += usize::from(decode(&mut d, &block).is_ok());
        assert!(d.table_size() <= 256);
    }
    assert!(accepted > 1000 && accepted < 59_000, "{accepted}");
}

#[test]
fn huffman_encoded_blocks_round_trip() {
    let mut name = Vec::new();
    huffman::encode(b"x-trace", &mut name);
    let mut value = Vec::new();
    huffman::encode(b"Mon, 21 Oct 2013 20:13:21 GMT", &mut value);
    let mut block = vec![0x00, 0x80 | name.len() as u8];
    block.extend_from_slice(&name);
    block.push(0x80 | value.len() as u8);
    block.extend_from_slice(&value);
    assert_eq!(
        decode(&mut decoder(), &block),
        Ok(expected(&[("x-trace", "Mon, 21 Oct 2013 20:13:21 GMT")]))
    );
}
