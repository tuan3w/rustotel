// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Zero-dependency gzip (RFC 1952) and zlib (RFC 1950) writers for the `Content-Encoding: gzip`
//! and `deflate` bodies that `OTEL_EXPORTER_OTLP_COMPRESSION=gzip|deflate` select.
//!
//! The Python exporter uses `gzip.GzipFile` (zlib level 9). This module produces a valid stream
//! with a single DEFLATE block: LZ77 (hash chains, lazy matching, 32 KiB window) followed by
//! the *fixed* Huffman code of RFC 1951 section 3.2.6; when that is not smaller than stored
//! blocks, stored blocks are emitted instead. Only the stream format matters to the receiver,
//! not the exact bytes. Ratio/CPU numbers and why there is no `flate2` dependency:
//! `porting/otlp.md`.
//!
//! No input makes it panic: table and buffer indices are bounded by construction (masks,
//! `MAX_MATCH`, the window size, and `pos + MIN_MATCH <= data.len()` checks before hashing),
//! and inputs too large for the `u32` hash positions fall back to stored blocks.

/// LZ77 window (RFC 1951 maximum distance).
const WINDOW: usize = 32768;
const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
/// Hash chain steps per position.
const MAX_CHAIN: usize = 48;
/// Stop searching once a match this long is found.
const NICE_MATCH: usize = 128;
/// Skip the lazy search when the current match is already this long.
const LAZY_MAX: usize = 32;

/// Tables of CRC-32 (IEEE 802.3) slicing-by-8.
const fn make_crc_tables() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut i = 0;
    while i < 256 {
        let mut s = 1;
        while s < 8 {
            let prev = t[s - 1][i];
            t[s][i] = t[0][(prev & 0xff) as usize] ^ (prev >> 8);
            s += 1;
        }
        i += 1;
    }
    t
}

static CRC_TABLES: [[u32; 256]; 8] = make_crc_tables();

/// CRC-32 of `data` (the value stored in the gzip trailer).
pub fn crc32(data: &[u8]) -> u32 {
    let t = &CRC_TABLES;
    let mut crc = !0u32;
    let mut chunks = data.chunks_exact(8);
    for c in &mut chunks {
        let lo = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) ^ crc;
        let hi = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
        crc = t[7][(lo & 0xff) as usize]
            ^ t[6][((lo >> 8) & 0xff) as usize]
            ^ t[5][((lo >> 16) & 0xff) as usize]
            ^ t[4][(lo >> 24) as usize]
            ^ t[3][(hi & 0xff) as usize]
            ^ t[2][((hi >> 8) & 0xff) as usize]
            ^ t[1][((hi >> 16) & 0xff) as usize]
            ^ t[0][(hi >> 24) as usize];
    }
    for &b in chunks.remainder() {
        crc = t[0][((crc ^ u32::from(b)) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
}

/// Adler-32 (RFC 1950) of `data`.
pub fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    // largest n such that 255*n*(n+1)/2 + (n+1)*(MOD-1) fits in u32
    const NMAX: usize = 5552;
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(NMAX) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    b << 16 | a
}

/// Base match length of length symbols 257..=285 (RFC 1951 3.2.5).
const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
/// Extra bits of length symbols 257..=285.
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];

const fn reverse_bits(mut v: u32, n: u32) -> u32 {
    let mut r = 0;
    let mut i = 0;
    while i < n {
        r = (r << 1) | (v & 1);
        v >>= 1;
        i += 1;
    }
    r
}

/// Fixed literal/length code of symbol `sym`: (bit-reversed code, length) for an LSB-first
/// writer.
const fn fixed_lit_code(sym: u32) -> (u32, u32) {
    let (code, n) = if sym < 144 {
        (0x30 + sym, 8)
    } else if sym < 256 {
        (0x190 + sym - 144, 9)
    } else if sym < 280 {
        (sym - 256, 7)
    } else {
        (0xC0 + sym - 280, 8)
    };
    (reverse_bits(code, n), n)
}

/// Codes of all 288 literal/length symbols. The narrowing casts are exact: codes are below 512
/// and at most 9 bits long.
const fn make_lit_table() -> [(u16, u8); 288] {
    let mut t = [(0u16, 0u8); 288];
    let mut s = 0;
    while s < 288 {
        let (c, n) = fixed_lit_code(s as u32);
        t[s] = (c as u16, n as u8);
        s += 1;
    }
    t
}

/// For match length 3..=258: (length symbol - 257, extra bits value). Both fit a `u8`: there
/// are 29 length symbols and at most 5 extra bits.
const fn make_len_table() -> [(u8, u8); 259] {
    let mut t = [(0u8, 0u8); 259];
    let mut len = 3;
    while len <= 258 {
        let mut i = 28;
        while LEN_BASE[i] as usize > len {
            i -= 1;
        }
        t[len] = (i as u8, (len - LEN_BASE[i] as usize) as u8);
        len += 1;
    }
    t
}

static LIT_CODES: [(u16, u8); 288] = make_lit_table();
static LEN_CODES: [(u8, u8); 259] = make_len_table();

/// Distance code (0..=29), extra bit count and extra value for `dist` in 1..=32768.
#[inline]
fn dist_code(dist: usize) -> (u32, u32, u32) {
    if dist <= 2 {
        return (dist as u32 - 1, 0, 0);
    }
    let l = (dist - 1) as u32;
    let nb = l.ilog2(); // >= 1 because dist >= 3
    let code = 2 * nb + ((l >> (nb - 1)) & 1);
    let extra = nb - 1;
    (code, extra, l & ((1 << extra) - 1))
}

/// LSB-first bit writer over the output vector.
struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter<'_> {
    #[inline]
    fn put(&mut self, value: u32, bits: u32) {
        self.acc |= u64::from(value) << self.n;
        self.n += bits;
        if self.n >= 32 {
            self.out.extend_from_slice(&(self.acc as u32).to_le_bytes());
            self.acc >>= 32;
            self.n -= 32;
        }
    }

    /// Writes the fixed Huffman code of literal/length symbol `sym` (0..=287).
    #[inline]
    fn symbol(&mut self, sym: usize) {
        let (c, n) = LIT_CODES[sym];
        self.put(u32::from(c), u32::from(n));
    }

    #[inline]
    fn matched(&mut self, len: usize, dist: usize) {
        let (ls, lextra) = LEN_CODES[len];
        self.symbol(257 + ls as usize);
        let eb = u32::from(LEN_EXTRA[ls as usize]);
        if eb != 0 {
            self.put(u32::from(lextra), eb);
        }
        let (dc, deb, dextra) = dist_code(dist);
        self.put(reverse_bits(dc, 5), 5);
        if deb != 0 {
            self.put(dextra, deb);
        }
    }

    fn finish(mut self) {
        while self.n > 0 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n = self.n.saturating_sub(8);
        }
    }
}

/// Reusable gzip/zlib compressor: LZ77 with hash chains plus the fixed Huffman code. The hash
/// tables are kept between calls to avoid reallocating.
pub struct Gzip {
    head: Vec<u32>,
    prev: Vec<u32>,
}

impl Default for Gzip {
    fn default() -> Self {
        Gzip::new()
    }
}

/// Hash bucket of the three bytes at `pos`; the caller guarantees `pos + MIN_MATCH <= data.len()`.
#[inline]
fn hash3(data: &[u8], pos: usize) -> usize {
    let v = u32::from(data[pos]) | u32::from(data[pos + 1]) << 8 | u32::from(data[pos + 2]) << 16;
    (v.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
}

impl Gzip {
    /// A compressor with empty hash tables.
    pub fn new() -> Self {
        Gzip {
            head: vec![0; HASH_SIZE],
            prev: vec![0; WINDOW],
        }
    }

    /// Append a complete gzip member holding `data` to `out`.
    pub fn compress(&mut self, data: &[u8], out: &mut Vec<u8>) {
        put_gzip_header(out);
        self.deflate(data, out);
        put_gzip_trailer(data, out);
    }

    /// Append a zlib stream (RFC 1950: `78 9c` header, DEFLATE, big-endian Adler-32) holding
    /// `data` to `out`: what Python's `zlib.compress` produces for `Content-Encoding: deflate`.
    pub fn compress_zlib(&mut self, data: &[u8], out: &mut Vec<u8>) {
        out.extend_from_slice(&[0x78, 0x9c]);
        self.deflate(data, out);
        out.extend_from_slice(&adler32(data).to_be_bytes());
    }

    /// Raw DEFLATE: LZ77 + fixed Huffman, or stored blocks when those are not larger.
    fn deflate(&mut self, data: &[u8], out: &mut Vec<u8>) {
        let body_start = out.len();
        // Hash chain positions are stored as `pos + 1` in a `u32`: stored blocks for absurd sizes.
        let too_big = u32::try_from(data.len()).map_or(true, |len| len >= u32::MAX - 1);
        if !too_big {
            self.deflate_fixed(data, out);
        }
        let stored_size = data.len() + 5 * data.len().div_ceil(65535).max(1);
        if too_big || out.len() - body_start > stored_size {
            out.truncate(body_start);
            deflate_stored(data, out);
        }
    }

    /// Longest match for `pos` among the hash chain; `(len, dist)` with `len >= MIN_MATCH`.
    #[inline]
    fn longest_match(&self, data: &[u8], pos: usize, h: usize, prev_len: usize) -> (usize, usize) {
        let max_len = MAX_MATCH.min(data.len() - pos);
        let mut best_len = prev_len.max(MIN_MATCH - 1);
        let mut best_dist = 0;
        if max_len < MIN_MATCH {
            return (0, 0);
        }
        let mut cand = self.head[h] as usize;
        let mut chain = MAX_CHAIN;
        let limit = pos.saturating_sub(WINDOW);
        while cand != 0 && chain > 0 {
            let c = cand - 1;
            if c < limit || c >= pos {
                break;
            }
            // cheap rejection: the byte that would extend the best match, then the first byte
            if best_len < max_len
                && data[c + best_len] == data[pos + best_len]
                && data[c] == data[pos]
            {
                let mut l = 0;
                while l < max_len && data[c + l] == data[pos + l] {
                    l += 1;
                }
                if l > best_len {
                    best_len = l;
                    best_dist = pos - c;
                    if l >= NICE_MATCH || l == max_len {
                        break;
                    }
                }
            }
            let next = self.prev[c % WINDOW] as usize;
            if next > c {
                break;
            }
            cand = next;
            chain -= 1;
        }
        if best_dist == 0 {
            (0, 0)
        } else {
            (best_len, best_dist)
        }
    }

    /// Chains `pos` into bucket `h`. `deflate` only runs for inputs shorter than `u32::MAX - 1`
    /// bytes, so `pos + 1` fits a `u32`.
    #[inline]
    fn link(&mut self, h: usize, pos: usize) {
        self.prev[pos % WINDOW] = self.head[h];
        self.head[h] = pos as u32 + 1;
    }

    #[inline]
    fn insert(&mut self, data: &[u8], pos: usize) {
        self.link(hash3(data, pos), pos);
    }

    /// `data` as one final fixed-Huffman block with lazy LZ77 matching: a match found at a
    /// position is held back (`pending`) until the next position shows whether a longer one
    /// starts there.
    fn deflate_fixed(&mut self, data: &[u8], out: &mut Vec<u8>) {
        self.head.fill(0);
        let mut w = BitWriter { out, acc: 0, n: 0 };
        w.put(0b011, 3); // BFINAL = 1, BTYPE = 01 (fixed Huffman)
        let n = data.len();
        let mut pos = 0;
        let mut pending: Option<(usize, usize)> = None;
        while pos < n {
            let (mut len, mut dist) = (0, 0);
            let have_hash = pos + MIN_MATCH <= n;
            if have_hash {
                let h = hash3(data, pos);
                if pending.is_none_or(|(l, _)| l < LAZY_MAX) {
                    (len, dist) = self.longest_match(data, pos, h, pending.map_or(0, |(l, _)| l));
                }
                self.link(h, pos);
            }
            if let Some((plen, pdist)) = pending.take() {
                if len > plen {
                    // the longer match starts one byte later: the previous byte is a literal
                    w.symbol(usize::from(data[pos - 1]));
                    pending = Some((len, dist));
                    pos += 1;
                    continue;
                }
                w.matched(plen, pdist);
                // pos - 1 and pos are already chained; chain the rest of the covered bytes
                let end = pos - 1 + plen;
                for p in pos + 1..end {
                    if p + MIN_MATCH <= n {
                        self.insert(data, p);
                    }
                }
                pos = end;
                continue;
            }
            if len >= MIN_MATCH {
                pending = Some((len, dist));
            } else {
                w.symbol(usize::from(data[pos]));
            }
            pos += 1;
        }
        // A pending match starts at `pos` with `pos + MIN_MATCH <= n`, so the loop runs at least
        // once more and resolves it.
        debug_assert!(
            pending.is_none(),
            "unresolved lazy match at the end of input"
        );
        w.symbol(256);
        w.finish();
    }
}

/// Largest payload of a stored DEFLATE block (a `u16` length).
const STORED_BLOCK_MAX: usize = u16::MAX as usize;

fn put_gzip_header(out: &mut Vec<u8>) {
    // magic, deflate, no flags, mtime 0, no extra flags, OS 255 (unknown)
    out.extend_from_slice(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff]);
}

/// CRC-32 and `ISIZE`, which RFC 1952 defines modulo 2^32.
fn put_gzip_trailer(data: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
}

/// Stored (uncompressed) DEFLATE blocks.
#[allow(
    clippy::expect_used,
    reason = "chunks are at most `STORED_BLOCK_MAX` = 65535 bytes"
)]
fn deflate_stored(data: &[u8], out: &mut Vec<u8>) {
    if data.is_empty() {
        out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
        return;
    }
    let mut chunks = data.chunks(STORED_BLOCK_MAX).peekable();
    while let Some(chunk) = chunks.next() {
        out.push(u8::from(chunks.peek().is_none()));
        let len = u16::try_from(chunk.len()).expect("chunk length fits the 16-bit LEN field");
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
}

/// One-shot [`Gzip::compress`] with a fresh compressor.
pub fn gzip_compress(data: &[u8], out: &mut Vec<u8>) {
    Gzip::new().compress(data, out);
}

/// One-shot [`Gzip::compress_zlib`] with a fresh compressor.
pub fn zlib_compress(data: &[u8], out: &mut Vec<u8>) {
    Gzip::new().compress_zlib(data, out);
}

/// Appends a gzip member holding `data` as stored (uncompressed) DEFLATE blocks only.
pub fn gzip_stored(data: &[u8], out: &mut Vec<u8>) {
    put_gzip_header(out);
    deflate_stored(data, out);
    put_gzip_trailer(data, out);
}
