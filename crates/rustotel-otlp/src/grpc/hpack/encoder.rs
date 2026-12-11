//! Encoding of request header fields. Only two representations are used, both stateless:
//! a fully indexed static-table entry, and a literal that is never added to the peer's
//! dynamic table. Strings are written without Huffman coding.

/// Static-table indexes of the names and entries the request headers use (RFC 7541
/// Appendix A).
pub(in crate::grpc) mod index {
    pub(in crate::grpc) const AUTHORITY: usize = 1;
    pub(in crate::grpc) const METHOD_POST: usize = 3;
    pub(in crate::grpc) const PATH: usize = 4;
    pub(in crate::grpc) const SCHEME_HTTP: usize = 6;
    pub(in crate::grpc) const CONTENT_TYPE: usize = 31;
    pub(in crate::grpc) const USER_AGENT: usize = 58;
}

/// The name of a literal field.
pub(in crate::grpc) enum Name<'a> {
    /// A static-table entry's name.
    Indexed(usize),
    Literal(&'a [u8]),
}

/// Appends an indexed field (section 6.1).
pub(in crate::grpc) fn put_indexed(out: &mut Vec<u8>, index: usize) {
    put_int(out, 7, 0x80, index);
}

/// Appends a literal field that is not added to the dynamic table: "without indexing"
/// (section 6.2.2), or "never indexed" (6.2.3) when intermediaries must not index it either,
/// as for credentials.
pub(in crate::grpc) fn put_literal(out: &mut Vec<u8>, name: Name, value: &[u8], sensitive: bool) {
    let flags = if sensitive { 0x10 } else { 0x00 };
    match name {
        Name::Indexed(index) => put_int(out, 4, flags, index),
        Name::Literal(name) => {
            out.push(flags);
            put_string(out, name);
        }
    }
    put_string(out, value);
}

fn put_string(out: &mut Vec<u8>, bytes: &[u8]) {
    put_int(out, 7, 0x00, bytes.len());
    out.extend_from_slice(bytes);
}

/// Appends `value` as a `prefix`-bit-prefix integer (section 5.1) under the flag bits `flags`.
fn put_int(out: &mut Vec<u8>, prefix: u32, flags: u8, mut value: usize) {
    let max = (1usize << prefix) - 1;
    if value < max {
        // `value < 2^prefix <= 128` fits the low bits.
        out.push(flags | value as u8);
        return;
    }
    out.push(flags | max as u8);
    value -= max;
    while value >= 0x80 {
        out.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}
