use super::*;

fn hex(text: &str) -> Vec<u8> {
    text.split_whitespace()
        .flat_map(|word| {
            (0..word.len() / 2)
                .map(move |i| u8::from_str_radix(&word[2 * i..2 * i + 2], 16).unwrap())
        })
        .collect()
}

fn decoded(input: &[u8]) -> Result<String, HuffmanError> {
    let mut out = Vec::new();
    decode(input, &mut out)?;
    Ok(String::from_utf8(out).unwrap())
}

#[test]
fn rfc7541_appendix_c_strings() {
    for (encoded, plain) in [
        ("f1e3 c2e5 f23a 6ba0 ab90 f4ff", "www.example.com"),
        ("a8eb 1064 9cbf", "no-cache"),
        ("25a8 49e9 5ba9 7d7f", "custom-key"),
        ("25a8 49e9 5bb8 e8b4 bf", "custom-value"),
        ("6402", "302"),
        ("aec3 771a 4b", "private"),
        ("640e ff", "307"),
        ("9bd9 ab", "gzip"),
    ] {
        assert_eq!(decoded(&hex(encoded)).as_deref(), Ok(plain));
    }
}

#[test]
fn code_is_prefix_free_and_complete() {
    // Kraft sum of a complete prefix code is exactly 1; shortest-first ordering of the
    // left-aligned codes then detects any prefix relation between neighbours.
    let kraft: u64 = LENGTHS.iter().map(|&len| 1u64 << (30 - len)).sum();
    assert_eq!(kraft, 1 << 30);
    let mut codes: Vec<(u32, u8)> = (0..257)
        .map(|i| (CODES[i] << (30 - LENGTHS[i]), LENGTHS[i]))
        .collect();
    codes.sort_unstable();
    for pair in codes.windows(2) {
        let (low, len) = pair[0];
        assert!(pair[1].0 >= low + (1 << (30 - len)), "{pair:?}");
    }
    assert_eq!((CODES[256], LENGTHS[256]), (0x3fff_ffff, 30));
}

#[test]
fn every_symbol_round_trips() {
    for byte in 0..=255u8 {
        let mut encoded = Vec::new();
        encode(&[byte], &mut encoded);
        let mut out = Vec::new();
        decode(&encoded, &mut out).unwrap();
        assert_eq!(out, [byte]);
    }
}

#[test]
fn pseudo_random_strings_round_trip() {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for len in 0..300 {
        let plain: Vec<u8> = (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect();
        let mut encoded = Vec::new();
        encode(&plain, &mut encoded);
        let mut out = Vec::new();
        decode(&encoded, &mut out).unwrap();
        assert_eq!(out, plain);
    }
}

#[test]
fn eos_inside_a_string_is_rejected() {
    assert_eq!(decoded(&[0xff, 0xff, 0xff, 0xfc]), Err(HuffmanError::Eos));
}

#[test]
fn padding_must_be_a_short_run_of_ones() {
    // 'a' is 00011; padding 111 is valid, 000 is not.
    assert_eq!(decoded(&[0b0001_1111]).as_deref(), Ok("a"));
    assert_eq!(decoded(&[0b0001_1000]), Err(HuffmanError::Padding));
    // A whole byte of padding (8 bits) is too long even though it is all ones.
    assert_eq!(decoded(&[0b0001_1111, 0xff]), Err(HuffmanError::Padding));
}

#[test]
fn empty_input_is_an_empty_string() {
    assert_eq!(decoded(&[]).as_deref(), Ok(""));
}
