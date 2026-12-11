//! What a gRPC server says about a call: status codes, the status headers and `RetryInfo`.

use std::fmt;
use std::time::Duration;

/// A gRPC status code (`grpc/doc/statuscodes.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(
    missing_docs,
    reason = "the variants are the specified status code names"
)]
pub enum Code {
    Ok,
    Cancelled,
    Unknown,
    InvalidArgument,
    DeadlineExceeded,
    NotFound,
    AlreadyExists,
    PermissionDenied,
    ResourceExhausted,
    FailedPrecondition,
    Aborted,
    OutOfRange,
    Unimplemented,
    Internal,
    Unavailable,
    DataLoss,
    Unauthenticated,
}

const CODES: [(Code, &str); 17] = [
    (Code::Ok, "OK"),
    (Code::Cancelled, "CANCELLED"),
    (Code::Unknown, "UNKNOWN"),
    (Code::InvalidArgument, "INVALID_ARGUMENT"),
    (Code::DeadlineExceeded, "DEADLINE_EXCEEDED"),
    (Code::NotFound, "NOT_FOUND"),
    (Code::AlreadyExists, "ALREADY_EXISTS"),
    (Code::PermissionDenied, "PERMISSION_DENIED"),
    (Code::ResourceExhausted, "RESOURCE_EXHAUSTED"),
    (Code::FailedPrecondition, "FAILED_PRECONDITION"),
    (Code::Aborted, "ABORTED"),
    (Code::OutOfRange, "OUT_OF_RANGE"),
    (Code::Unimplemented, "UNIMPLEMENTED"),
    (Code::Internal, "INTERNAL"),
    (Code::Unavailable, "UNAVAILABLE"),
    (Code::DataLoss, "DATA_LOSS"),
    (Code::Unauthenticated, "UNAUTHENTICATED"),
];

impl Code {
    /// The code for a `grpc-status` number; numbers above 16 are [`Code::Unknown`].
    pub fn from_number(number: u32) -> Code {
        usize::try_from(number)
            .ok()
            .and_then(|i| CODES.get(i))
            .map_or(Code::Unknown, |&(code, _)| code)
    }

    /// The code named `name`, like Python's `StatusCode[name.upper()]`.
    pub fn from_name(name: &str) -> Option<Code> {
        CODES
            .iter()
            .find(|(_, candidate)| candidate.eq_ignore_ascii_case(name))
            .map(|&(code, _)| code)
    }

    /// The upper-case name, `UNAVAILABLE` for [`Code::Unavailable`].
    pub fn name(self) -> &'static str {
        CODES[self as usize].1
    }
}

impl fmt::Display for Code {
    /// Like `str(grpc.StatusCode.UNAVAILABLE)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "StatusCode.{}", self.name())
    }
}

/// A set of status codes: the ones an export is retried on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeSet(u32);

impl CodeSet {
    /// The codes the stock exporter retries (`_RETRYABLE_ERROR_CODES`).
    pub const RETRYABLE: CodeSet = CodeSet::of(&[
        Code::Cancelled,
        Code::DeadlineExceeded,
        Code::ResourceExhausted,
        Code::Aborted,
        Code::OutOfRange,
        Code::Unavailable,
        Code::DataLoss,
    ]);

    /// The set holding exactly `codes`.
    pub const fn of(codes: &[Code]) -> CodeSet {
        let mut bits = 0;
        let mut i = 0;
        while i < codes.len() {
            bits |= 1 << codes[i] as u32;
            i += 1;
        }
        CodeSet(bits)
    }

    /// This set plus `code`.
    pub const fn with(self, code: Code) -> CodeSet {
        CodeSet(self.0 | 1 << code as u32)
    }

    /// Whether `code` is in the set.
    pub fn contains(self, code: Code) -> bool {
        self.0 >> code as u32 & 1 == 1
    }
}

/// A call that did not end in `OK`, or did not reach the server's handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Status {
    pub(super) code: Code,
    pub(super) message: String,
    /// Delay the server asked for with `RetryInfo`.
    pub(super) retry_delay: Option<Duration>,
}

impl Status {
    pub(super) fn new(code: Code, message: impl Into<String>) -> Self {
        Status {
            code,
            message: message.into(),
            retry_delay: None,
        }
    }
}

/// `grpc-message` is percent-encoded (PROTOCOL-HTTP2.md): invalid escapes stay as they are.
pub(super) fn decode_message(raw: &[u8]) -> String {
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let escaped = raw
            .get(i + 1..i + 3)
            .and_then(|hex| Some(hex_value(hex[0])? << 4 | hex_value(hex[1])?));
        match (raw[i], escaped) {
            (b'%', Some(byte)) => {
                bytes.push(byte);
                i += 3;
            }
            (byte, _) => {
                bytes.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn hex_value(digit: u8) -> Option<u8> {
    char::from(digit).to_digit(16).map(|d| d as u8)
}

/// Standard base64, padded or not: `-bin` metadata may be either (PROTOCOL-HTTP2.md).
pub(super) fn base64_decode(text: &[u8]) -> Option<Vec<u8>> {
    let text = text
        .strip_suffix(b"==")
        .or(text.strip_suffix(b"="))
        .unwrap_or(text);
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in text {
        let sextet = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = acc << 6 | u32::from(sextet);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    (text.len() % 4 != 1).then_some(out)
}

/// A protobuf field value of the two wire types the messages here use.
#[derive(Clone, Copy)]
enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

/// The fields of a protobuf message; ends at the first malformed field and skips the
/// fixed-width wire types.
fn fields(mut buf: &[u8]) -> impl Iterator<Item = (u64, Value<'_>)> {
    std::iter::from_fn(move || loop {
        let (tag, rest) = varint(buf)?;
        let (value, rest) = match tag & 7 {
            0 => {
                let (v, rest) = varint(rest)?;
                (Value::Varint(v), rest)
            }
            2 => {
                let (len, rest) = varint(rest)?;
                let (bytes, rest) = rest.split_at_checked(usize::try_from(len).ok()?)?;
                (Value::Bytes(bytes), rest)
            }
            1 => (Value::Varint(0), rest.get(8..)?),
            5 => (Value::Varint(0), rest.get(4..)?),
            _ => return None,
        };
        buf = rest;
        if tag & 7 == 0 || tag & 7 == 2 {
            return Some((tag >> 3, value));
        }
    })
}

fn varint(buf: &[u8]) -> Option<(u64, &[u8])> {
    let mut value = 0u64;
    for (i, &byte) in buf.iter().enumerate().take(10) {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((value, &buf[i + 1..]));
        }
    }
    None
}

fn bytes_field(buf: &[u8], number: u64) -> Option<&[u8]> {
    fields(buf).find_map(|(n, v)| match v {
        Value::Bytes(bytes) if n == number => Some(bytes),
        _ => None,
    })
}

/// `google.rpc.RetryInfo`: its `retry_delay` as a duration (`seconds + nanos / 1e9`, zero when
/// absent), negative and out-of-range values clamped to zero and `u32::MAX` seconds.
fn retry_info(message: &[u8]) -> Duration {
    let delay = bytes_field(message, 1).unwrap_or_default();
    let (mut seconds, mut nanos) = (0i64, 0i64);
    for (number, value) in fields(delay) {
        match (number, value) {
            (1, Value::Varint(v)) => seconds = v as i64,
            (2, Value::Varint(v)) => nanos = i64::from(v as i32),
            _ => {}
        }
    }
    let total = (seconds as f64 + nanos as f64 / 1e9).clamp(0.0, f64::from(u32::MAX));
    Duration::from_secs_f64(total)
}

/// The `RetryInfo` of a failed call: the `google.rpc.retryinfo-bin` trailer, the only place the
/// stock Python exporter reads it from.
pub(super) fn retry_delay(trailer: Option<&[u8]>) -> Option<Duration> {
    trailer.and_then(base64_decode).as_deref().map(retry_info)
}

#[cfg(test)]
mod tests;
