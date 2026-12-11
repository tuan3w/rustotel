// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Protobuf wire primitives: varints, tags, length-delimited fields and the length-prefix
//! back-patching the message encoders are built on.
//!
//! Every `put_*_field` writer follows proto3 rules (a field at its default is omitted) unless its
//! name says otherwise; the messages Python *sets* explicitly are written with
//! [`put_len_header`] / [`open`] regardless of their content.

pub(super) const WIRE_VARINT: u32 = 0;
pub(super) const WIRE_FIXED64: u32 = 1;
pub(super) const WIRE_LEN: u32 = 2;
pub(super) const WIRE_FIXED32: u32 = 5;

/// Widens a length or count. `usize` is at most 64 bits on every supported target, so this
/// never truncates.
#[inline]
pub(super) fn len_u64(n: usize) -> u64 {
    n as u64
}

/// Number of bytes of the base-128 varint of `v` (1..=10).
#[inline]
pub(super) fn varint_len(v: u64) -> usize {
    (64 - (v | 1).leading_zeros() as usize).div_ceil(7)
}

#[inline]
pub(super) fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v & 0x7f) as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Writes the varint of `v` over `dst`, whose length must be `varint_len(v)`.
fn write_varint_into(dst: &mut [u8], mut v: u64) {
    let last = dst.len().saturating_sub(1);
    for (i, byte) in dst.iter_mut().enumerate() {
        let continuation = if i < last { 0x80 } else { 0 };
        *byte = (v & 0x7f) as u8 | continuation;
        v >>= 7;
    }
}

#[inline]
pub(super) fn tag_len(field: u32) -> usize {
    varint_len(u64::from(field << 3))
}

#[inline]
pub(super) fn put_tag(out: &mut Vec<u8>, field: u32, wire: u32) {
    put_varint(out, u64::from(field << 3 | wire));
}

/// Total size of a length-delimited field whose body is `body_len` bytes.
#[inline]
pub(super) fn len_field_len(field: u32, body_len: usize) -> usize {
    tag_len(field) + varint_len(len_u64(body_len)) + body_len
}

/// Tag and length of a length-delimited field whose body size is known up front; the caller
/// writes exactly `body_len` bytes next.
#[inline]
pub(super) fn put_len_header(out: &mut Vec<u8>, field: u32, body_len: usize) {
    put_tag(out, field, WIRE_LEN);
    put_varint(out, len_u64(body_len));
}

/// A `bytes`/`string` field, written even when empty.
#[inline]
pub(super) fn put_bytes_field(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    put_len_header(out, field, bytes.len());
    out.extend_from_slice(bytes);
}

/// proto3 `string` field: omitted when empty.
#[inline]
pub(super) fn put_str_field(out: &mut Vec<u8>, field: u32, s: &str) {
    if !s.is_empty() {
        put_bytes_field(out, field, s.as_bytes());
    }
}

/// Size [`put_str_field`] writes.
#[inline]
pub(super) fn str_field_len(field: u32, s: &str) -> usize {
    if s.is_empty() {
        0
    } else {
        len_field_len(field, s.len())
    }
}

/// proto3 `uint32`/`uint64`/enum field: omitted when zero.
#[inline]
pub(super) fn put_varint_field(out: &mut Vec<u8>, field: u32, v: u64) {
    if v != 0 {
        put_tag(out, field, WIRE_VARINT);
        put_varint(out, v);
    }
}

/// proto3 `fixed64` field: omitted when zero.
#[inline]
pub(super) fn put_fixed64_field(out: &mut Vec<u8>, field: u32, v: u64) {
    if v != 0 {
        put_tag(out, field, WIRE_FIXED64);
        out.extend_from_slice(&v.to_le_bytes());
    }
}

/// A `fixed32` field, written even at zero.
#[inline]
pub(super) fn put_fixed32_field(out: &mut Vec<u8>, field: u32, v: u32) {
    put_tag(out, field, WIRE_FIXED32);
    out.extend_from_slice(&v.to_le_bytes());
}

/// A length-delimited field whose length prefix is still to be patched: see [`open`].
#[must_use = "an opened length prefix must be closed"]
pub(super) struct Prefix {
    at: usize,
    width: usize,
}

/// Starts a length-delimited field: writes the tag and reserves `width` bytes for the length.
/// `width` is a guess of the final varint width (see [`Prefix::close`]); the body is then
/// appended to `out` and the prefix closed.
#[inline]
pub(super) fn open(out: &mut Vec<u8>, field: u32, width: usize) -> Prefix {
    put_tag(out, field, WIRE_LEN);
    let at = out.len();
    out.resize(at + width, 0);
    Prefix { at, width }
}

impl Prefix {
    /// Patches the length of everything written since [`open`]. When the reserved width is not
    /// the minimal varint width of the body the body is shifted, so any guess is correct and
    /// only a wrong one costs a `memmove`.
    pub(super) fn close(self, out: &mut Vec<u8>) {
        let Prefix { at, width } = self;
        let body = at + width;
        let len = out.len() - body;
        let need = varint_len(len_u64(len));
        if need < width {
            out.copy_within(body.., at + need);
            out.truncate(out.len() - (width - need));
        } else if need > width {
            let extra = need - width;
            let old = out.len();
            out.resize(old + extra, 0);
            out.copy_within(body..old, body + extra);
        }
        write_varint_into(&mut out[at..at + need], len_u64(len));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, v);
        out
    }

    #[test]
    fn varint_boundaries() {
        for (v, bytes) in [
            (0u64, vec![0x00]),
            (127, vec![0x7f]),
            (128, vec![0x80, 0x01]),
            (16_383, vec![0xff, 0x7f]),
            (16_384, vec![0x80, 0x80, 0x01]),
            (2_097_151, vec![0xff, 0xff, 0x7f]),
            (2_097_152, vec![0x80, 0x80, 0x80, 0x01]),
            (
                u64::MAX,
                vec![0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01],
            ),
        ] {
            assert_eq!(varint(v), bytes, "{v}");
            assert_eq!(varint_len(v), bytes.len(), "{v}");
        }
    }

    #[test]
    fn close_patches_every_width_guess() {
        for body_len in [0usize, 1, 127, 128, 16_383, 16_384, 2_097_151, 2_097_152] {
            for width in 1..=4 {
                let mut out = vec![0xAA];
                let prefix = open(&mut out, 1, width);
                out.resize(out.len() + body_len, 0x55);
                prefix.close(&mut out);

                let mut expected = vec![0xAA, 0x0a];
                put_varint(&mut expected, len_u64(body_len));
                expected.resize(expected.len() + body_len, 0x55);
                assert!(out == expected, "body {body_len}, width {width}");
            }
        }
    }
}
