// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Correctness of the zero-dependency gzip writer: every stream is decoded by python's `gzip`
//! and `zlib` modules (the receivers a collector would be, modulo language) and compared.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "test code"
)]

#[path = "support/python.rs"]
mod python;

use python::{verify_gzip_with_python, verify_zlib_with_python};
use rustotel_otlp::gzip::{adler32, crc32, gzip_compress, gzip_stored, zlib_compress, Gzip};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/golden/{name}.bin",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() >> 24) as u8).collect()
    }
}

fn text(n: usize) -> Vec<u8> {
    let words = [
        "http.method",
        "GET",
        "span",
        "opentelemetry",
        "instrumentation",
        "attribute",
        "service.name",
        "appdb",
        "/api/v1/projects",
    ];
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut out = Vec::new();
    while out.len() < n {
        out.extend_from_slice(words[(rng.next() % words.len() as u64) as usize].as_bytes());
        out.push(b" ,;="[(rng.next() % 4) as usize]);
    }
    out.truncate(n);
    out
}

fn corpus() -> Vec<(String, Vec<u8>)> {
    let mut rng = Rng(12345);
    let mut cases: Vec<(String, Vec<u8>)> = vec![
        ("empty".into(), vec![]),
        ("one".into(), vec![7]),
        ("two".into(), vec![7, 7]),
        ("three same".into(), vec![9, 9, 9]),
        ("abcabc".into(), b"abcabc".to_vec()),
        ("all byte values".into(), (0..=255u8).collect()),
        (
            "all byte values x4".into(),
            (0..=255u8).cycle().take(1024).collect(),
        ),
    ];
    for n in (1..=600).chain([1000, 4096, 65535, 65536, 70000]) {
        cases.push((format!("run of {n}"), vec![b'a'; n]));
    }
    for n in [1, 17, 255, 256, 1000, 32768, 100_000] {
        cases.push((format!("random {n}"), rng.bytes(n)));
    }
    for n in [100, 10_000, 200_000] {
        cases.push((format!("text {n}"), text(n)));
    }
    // matches exactly at / beyond the 32 KiB window
    for gap in [32766usize, 32767, 32768, 32769, 40000] {
        let head = rng.bytes(gap);
        let mut d = head.clone();
        d.extend_from_slice(&head[..500.min(gap)]);
        cases.push((format!("repeat at distance {gap}"), d));
    }
    // overlapping matches (distance < length)
    for dist in 1..=8usize {
        let mut d: Vec<u8> = (0..dist as u8).collect();
        for i in 0..500 {
            d.push(d[i]);
        }
        cases.push((format!("overlapping copy distance {dist}"), d));
    }
    for name in [
        "exhaustive",
        "server_span",
        "large_span",
        "big_batch",
        "big_batch_grouped",
        "attribute_values",
        "exception_event",
    ] {
        cases.push((format!("fixture {name}"), fixture(name)));
    }
    cases
}

#[test]
fn crc32_check_values() {
    assert_eq!(crc32(b""), 0);
    assert_eq!(crc32(b"123456789"), 0xCBF43926);
    assert_eq!(
        crc32(b"The quick brown fox jumps over the lazy dog"),
        0x414FA339
    );
    // every length around the 8-byte slicing boundary
    let data = text(100);
    let mut running = !0u32;
    for (i, b) in data.iter().enumerate() {
        // bytewise reference
        running ^= u32::from(*b);
        for _ in 0..8 {
            running = if running & 1 != 0 {
                0xEDB8_8320 ^ (running >> 1)
            } else {
                running >> 1
            };
        }
        assert_eq!(crc32(&data[..=i]), !running, "len {}", i + 1);
    }
}

#[test]
fn gzip_streams_decode_with_python() {
    let cases = corpus();
    let mut verify = Vec::new();
    let mut reusable = Gzip::new();
    for (name, data) in &cases {
        let mut one_shot = Vec::new();
        gzip_compress(data, &mut one_shot);
        let mut reused = Vec::new();
        reusable.compress(data, &mut reused);
        assert_eq!(
            one_shot, reused,
            "{name}: a reused compressor must produce the same stream"
        );
        verify.push((one_shot, data.clone()));
    }
    verify_gzip_with_python(&verify);
}

#[test]
fn stored_gzip_streams_decode_with_python() {
    let mut verify = Vec::new();
    for n in [
        0usize, 1, 65534, 65535, 65536, 65537, 131_070, 131_071, 200_000,
    ] {
        let data = text(n);
        let mut out = Vec::new();
        gzip_stored(&data, &mut out);
        verify.push((out, data));
    }
    verify_gzip_with_python(&verify);
}

#[test]
fn compressor_appends_after_existing_bytes() {
    let mut out = vec![1, 2, 3];
    gzip_compress(b"hello hello hello", &mut out);
    assert_eq!(&out[..3], [1, 2, 3]);
    verify_gzip_with_python(&[(out[3..].to_vec(), b"hello hello hello".to_vec())]);
}

#[test]
fn incompressible_data_never_expands_much() {
    let data = Rng(99).bytes(100_000);
    let mut out = Vec::new();
    gzip_compress(&data, &mut out);
    // stored fallback: 18 bytes of gzip framing + 5 bytes per 65535-byte block
    assert!(
        out.len() <= data.len() + 18 + 5 * 2,
        "{} > {}",
        out.len(),
        data.len()
    );
}

#[test]
fn compresses_a_realistic_batch() {
    let data = fixture("big_batch");
    let mut out = Vec::new();
    gzip_compress(&data, &mut out);
    let ratio = data.len() as f64 / out.len() as f64;
    println!(
        "big_batch: {} -> {} bytes (x{ratio:.2})",
        data.len(),
        out.len()
    );
    assert!(ratio > 2.5, "ratio {ratio}");
}

/// Numbers for `porting/otlp.md`: `cargo test --release -p rustotel-otlp --test gzip -- --ignored --nocapture`.
#[test]
#[ignore]
fn gzip_numbers() {
    for name in [
        "server_span",
        "big_batch",
        "big_batch_grouped",
        "exception_event",
    ] {
        let data = fixture(name);
        let mut stored = Vec::new();
        rustotel_otlp::gzip::gzip_stored(&data, &mut stored);
        let mut z = Gzip::new();
        let mut out = Vec::new();
        z.compress(&data, &mut out);
        let start = std::time::Instant::now();
        let mut iters = 0u32;
        while start.elapsed() < std::time::Duration::from_millis(600) {
            out.clear();
            z.compress(&data, &mut out);
            iters += 1;
        }
        let per = start.elapsed().as_secs_f64() / f64::from(iters);
        println!(
            "{name}: raw {} B, stored {} B, lz77+fixed {} B (x{:.2}), {:.1} us/iter, {:.0} MB/s",
            data.len(),
            stored.len(),
            out.len(),
            data.len() as f64 / out.len() as f64,
            per * 1e6,
            data.len() as f64 / per / 1e6
        );
    }
}

#[test]
fn adler32_check_values() {
    assert_eq!(adler32(b""), 1);
    assert_eq!(adler32(b"Wikipedia"), 0x11E60398);
    // bytewise reference across the NMAX = 5552 block boundary
    let data = text(20_000);
    for n in [1usize, 5551, 5552, 5553, 11_104, 11_105, 20_000] {
        let (mut a, mut b) = (1u64, 0u64);
        for &x in &data[..n] {
            a = (a + u64::from(x)) % 65521;
            b = (b + a) % 65521;
        }
        assert_eq!(adler32(&data[..n]), (b << 16 | a) as u32, "len {n}");
    }
    let ff = vec![0xffu8; 100_000];
    let (mut a, mut b) = (1u64, 0u64);
    for &x in &ff {
        a = (a + u64::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    assert_eq!(adler32(&ff), (b << 16 | a) as u32);
}

#[test]
fn zlib_streams_decode_with_python() {
    let cases = corpus();
    let mut reusable = Gzip::new();
    let mut verify = Vec::new();
    for (name, data) in &cases {
        let mut one_shot = Vec::new();
        zlib_compress(data, &mut one_shot);
        let mut reused = Vec::new();
        reusable.compress_zlib(data, &mut reused);
        assert_eq!(one_shot, reused, "{name}");
        assert_eq!(&one_shot[..2], [0x78, 0x9c], "{name}");
        verify.push((one_shot, data.clone()));
    }
    verify_zlib_with_python(&verify);
}
