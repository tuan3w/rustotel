//! The HTTP/2 frame layer (RFC 9113 sections 4 and 6): parsing of what the client acts on and
//! writers for what it sends.

use std::fmt;

/// Length of the frame header.
pub(super) const HEADER_LEN: usize = 9;
/// The largest payload this client sends or accepts: the default `SETTINGS_MAX_FRAME_SIZE`,
/// which every peer must support, so the setting is never negotiated.
pub(super) const MAX_PAYLOAD: usize = 16_384;
/// The client connection preface (section 3.4).
pub(super) const PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const PUSH_PROMISE: u8 = 5;
const PING: u8 = 6;
const GOAWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;
const CONTINUATION: u8 = 9;

const END_STREAM: u8 = 0x1;
const ACK: u8 = 0x1;
const END_HEADERS: u8 = 0x4;
const PADDED: u8 = 0x8;
const PRIORITY: u8 = 0x20;

/// An HTTP/2 error code (section 7).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ErrorCode(pub(super) u32);

impl ErrorCode {
    pub(super) const NO_ERROR: ErrorCode = ErrorCode(0);
    pub(super) const PROTOCOL_ERROR: ErrorCode = ErrorCode(1);
    pub(super) const FLOW_CONTROL_ERROR: ErrorCode = ErrorCode(3);
    pub(super) const FRAME_SIZE_ERROR: ErrorCode = ErrorCode(6);
    pub(super) const REFUSED_STREAM: ErrorCode = ErrorCode(7);
    pub(super) const CANCEL: ErrorCode = ErrorCode(8);
    pub(super) const ENHANCE_YOUR_CALM: ErrorCode = ErrorCode(11);
    pub(super) const INADEQUATE_SECURITY: ErrorCode = ErrorCode(12);
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const NAMES: [&str; 14] = [
            "NO_ERROR",
            "PROTOCOL_ERROR",
            "INTERNAL_ERROR",
            "FLOW_CONTROL_ERROR",
            "SETTINGS_TIMEOUT",
            "STREAM_CLOSED",
            "FRAME_SIZE_ERROR",
            "REFUSED_STREAM",
            "CANCEL",
            "COMPRESSION_ERROR",
            "CONNECT_ERROR",
            "ENHANCE_YOUR_CALM",
            "INADEQUATE_SECURITY",
            "HTTP_1_1_REQUIRED",
        ];
        match usize::try_from(self.0).ok().and_then(|i| NAMES.get(i)) {
            Some(name) => f.write_str(name),
            None => write!(f, "error code {:#x}", self.0),
        }
    }
}

impl fmt::Debug for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// The peer broke a rule of the protocol; the connection cannot continue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Violation {
    pub(super) code: ErrorCode,
    pub(super) reason: &'static str,
}

impl Violation {
    pub(super) const fn new(code: ErrorCode, reason: &'static str) -> Self {
        Violation { code, reason }
    }
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.reason, self.code)
    }
}

const fn protocol(reason: &'static str) -> Violation {
    Violation::new(ErrorCode::PROTOCOL_ERROR, reason)
}

const fn frame_size(reason: &'static str) -> Violation {
    Violation::new(ErrorCode::FRAME_SIZE_ERROR, reason)
}

/// A parsed frame header (section 4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FrameHeader {
    pub(super) len: usize,
    pub(super) kind: u8,
    pub(super) flags: u8,
    pub(super) stream: u32,
}

impl FrameHeader {
    /// The header at the start of `bytes`, if it holds one.
    pub(super) fn parse(bytes: &[u8]) -> Option<FrameHeader> {
        let &[l0, l1, l2, kind, flags, s0, s1, s2, s3, ..] = bytes else {
            return None;
        };
        Some(FrameHeader {
            len: usize::from(l0) << 16 | usize::from(l1) << 8 | usize::from(l2),
            kind,
            flags,
            // The top bit is reserved and ignored.
            stream: u32::from_be_bytes([s0 & 0x7f, s1, s2, s3]),
        })
    }
}

/// A frame the client acts on, borrowing its payload.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Frame<'a> {
    Data {
        stream: u32,
        end_stream: bool,
        data: &'a [u8],
        /// Bytes charged to flow control: the whole payload, padding included.
        flow_len: usize,
    },
    Headers {
        stream: u32,
        end_stream: bool,
        end_headers: bool,
        block: &'a [u8],
    },
    Continuation {
        stream: u32,
        end_headers: bool,
        block: &'a [u8],
    },
    RstStream {
        stream: u32,
        code: ErrorCode,
    },
    Settings {
        ack: bool,
        /// `(identifier, value)` pairs.
        entries: Vec<(u16, u32)>,
    },
    Ping {
        ack: bool,
        data: [u8; 8],
    },
    GoAway {
        last_stream: u32,
        code: ErrorCode,
    },
    WindowUpdate {
        stream: u32,
        increment: u32,
    },
    /// PRIORITY and frame types this client does not know, which must be ignored (section 4.1).
    Ignored,
}

/// The payload of `payload` without its padding (section 6.1).
fn unpad(flags: u8, payload: &[u8]) -> Result<&[u8], Violation> {
    if flags & PADDED == 0 {
        return Ok(payload);
    }
    let (&pad, rest) = payload
        .split_first()
        .ok_or(frame_size("padded frame without a pad length"))?;
    rest.len()
        .checked_sub(usize::from(pad))
        .map(|len| &rest[..len])
        .ok_or(protocol("padding longer than the frame"))
}

impl<'a> Frame<'a> {
    /// Parses a frame whose complete `payload` has been read.
    ///
    /// # Errors
    ///
    /// A [`Violation`] when the frame is malformed, or is one this client forbids (PUSH_PROMISE:
    /// push is disabled in its SETTINGS).
    pub(super) fn parse(header: FrameHeader, payload: &'a [u8]) -> Result<Frame<'a>, Violation> {
        let FrameHeader {
            kind,
            flags,
            stream,
            ..
        } = header;
        let on_stream = || {
            if stream == 0 {
                Err(protocol("stream frame on stream 0"))
            } else {
                Ok(())
            }
        };
        let on_connection = || {
            if stream != 0 {
                Err(protocol("connection frame on a stream"))
            } else {
                Ok(())
            }
        };
        match kind {
            DATA => {
                on_stream()?;
                Ok(Frame::Data {
                    stream,
                    end_stream: flags & END_STREAM != 0,
                    data: unpad(flags, payload)?,
                    flow_len: payload.len(),
                })
            }
            HEADERS => {
                on_stream()?;
                let mut block = unpad(flags, payload)?;
                if flags & PRIORITY != 0 {
                    block = block
                        .get(5..)
                        .ok_or(frame_size("HEADERS shorter than its priority fields"))?;
                }
                Ok(Frame::Headers {
                    stream,
                    end_stream: flags & END_STREAM != 0,
                    end_headers: flags & END_HEADERS != 0,
                    block,
                })
            }
            CONTINUATION => {
                on_stream()?;
                Ok(Frame::Continuation {
                    stream,
                    end_headers: flags & END_HEADERS != 0,
                    block: payload,
                })
            }
            RST_STREAM => {
                on_stream()?;
                let code = u32_from(payload).ok_or(frame_size("RST_STREAM is not 4 bytes"))?;
                Ok(Frame::RstStream {
                    stream,
                    code: ErrorCode(code),
                })
            }
            SETTINGS => {
                on_connection()?;
                let ack = flags & ACK != 0;
                if ack && !payload.is_empty() {
                    return Err(frame_size("SETTINGS acknowledgement with a payload"));
                }
                if payload.len() % 6 != 0 {
                    return Err(frame_size("SETTINGS length is not a multiple of 6"));
                }
                let entries = payload
                    .chunks_exact(6)
                    .map(|e| {
                        (
                            u16::from_be_bytes([e[0], e[1]]),
                            u32::from_be_bytes([e[2], e[3], e[4], e[5]]),
                        )
                    })
                    .collect();
                Ok(Frame::Settings { ack, entries })
            }
            PUSH_PROMISE => Err(protocol("PUSH_PROMISE although push is disabled")),
            PING => {
                on_connection()?;
                let data = payload
                    .try_into()
                    .map_err(|_| frame_size("PING is not 8 bytes"))?;
                Ok(Frame::Ping {
                    ack: flags & ACK != 0,
                    data,
                })
            }
            GOAWAY => {
                on_connection()?;
                if payload.len() < 8 {
                    return Err(frame_size("GOAWAY shorter than 8 bytes"));
                }
                let last_stream =
                    u32::from_be_bytes([payload[0] & 0x7f, payload[1], payload[2], payload[3]]);
                let code = ErrorCode(u32::from_be_bytes([
                    payload[4], payload[5], payload[6], payload[7],
                ]));
                Ok(Frame::GoAway { last_stream, code })
            }
            WINDOW_UPDATE => {
                let increment = u32_from(payload)
                    .ok_or(frame_size("WINDOW_UPDATE is not 4 bytes"))?
                    & 0x7fff_ffff;
                if increment == 0 {
                    return Err(protocol("WINDOW_UPDATE of 0"));
                }
                Ok(Frame::WindowUpdate { stream, increment })
            }
            _ => Ok(Frame::Ignored),
        }
    }
}

fn u32_from(bytes: &[u8]) -> Option<u32> {
    bytes.try_into().ok().map(u32::from_be_bytes)
}

fn put_header(out: &mut Vec<u8>, len: usize, kind: u8, flags: u8, stream: u32) {
    debug_assert!(len <= 0xff_ffff);
    out.extend_from_slice(&(len as u32).to_be_bytes()[1..]);
    out.push(kind);
    out.push(flags);
    out.extend_from_slice(&stream.to_be_bytes());
}

/// A SETTINGS frame.
pub(super) fn put_settings(out: &mut Vec<u8>, settings: &[(u16, u32)]) {
    put_header(out, settings.len() * 6, SETTINGS, 0, 0);
    for &(id, value) in settings {
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&value.to_be_bytes());
    }
}

pub(super) fn put_settings_ack(out: &mut Vec<u8>) {
    put_header(out, 0, SETTINGS, ACK, 0);
}

pub(super) fn put_ping_ack(out: &mut Vec<u8>, data: [u8; 8]) {
    put_header(out, 8, PING, ACK, 0);
    out.extend_from_slice(&data);
}

pub(super) fn put_window_update(out: &mut Vec<u8>, stream: u32, increment: u32) {
    put_header(out, 4, WINDOW_UPDATE, 0, stream);
    out.extend_from_slice(&increment.to_be_bytes());
}

pub(super) fn put_rst_stream(out: &mut Vec<u8>, stream: u32, code: ErrorCode) {
    put_header(out, 4, RST_STREAM, 0, stream);
    out.extend_from_slice(&code.0.to_be_bytes());
}

/// A header block as HEADERS plus as many CONTINUATION frames as [`MAX_PAYLOAD`] requires. The
/// request body follows, so the stream is not ended here.
pub(super) fn put_headers(out: &mut Vec<u8>, stream: u32, block: &[u8]) {
    // An empty block still needs its HEADERS frame.
    let frames = block.len().div_ceil(MAX_PAYLOAD).max(1);
    for index in 0..frames {
        let chunk = &block
            [(index * MAX_PAYLOAD).min(block.len())..((index + 1) * MAX_PAYLOAD).min(block.len())];
        let kind = if index == 0 { HEADERS } else { CONTINUATION };
        let flags = if index + 1 == frames { END_HEADERS } else { 0 };
        put_header(out, chunk.len(), kind, flags, stream);
        out.extend_from_slice(chunk);
    }
}

/// A DATA frame carrying `chunk`, which must not exceed [`MAX_PAYLOAD`].
pub(super) fn put_data(out: &mut Vec<u8>, stream: u32, chunk: &[u8], end_stream: bool) {
    put_header(
        out,
        chunk.len(),
        DATA,
        if end_stream { END_STREAM } else { 0 },
        stream,
    );
    out.extend_from_slice(chunk);
}

#[cfg(test)]
mod tests;
