//! The client side of one HTTP/2 connection as a state machine without I/O.
//!
//! The caller moves bytes: what [`Connection::poll_transmit`] produces goes to the socket,
//! what the socket yields goes to [`Connection::receive`]. Nothing here reads a clock or
//! blocks, so every behaviour can be driven with crafted bytes.
//!
//! One request is in flight at a time (the exporter is sequential), which keeps flow control
//! to the connection window plus the window of that single stream. Every size that the peer
//! controls is bounded: frames, header blocks, header lists, the response body, the dynamic
//! table. A peer that exceeds a bound or the protocol makes [`Connection::receive`] fail, and
//! the connection must then be dropped.

use super::frame::{self, ErrorCode, Frame, FrameHeader, Violation, HEADER_LEN, MAX_PAYLOAD};
use super::hpack::{Decoder, HpackError};
use std::fmt;
use std::mem;

/// Largest response body accepted, the usual gRPC receive limit.
const MAX_RESPONSE_BODY: usize = 4 << 20;
/// Largest header list, and header block, accepted. Advertised as `SETTINGS_MAX_HEADER_LIST_SIZE`.
const MAX_HEADER_LIST: usize = 64 << 10;
/// Dynamic table size the peer may use: the default of `SETTINGS_HEADER_TABLE_SIZE`.
const HEADER_TABLE_SIZE: usize = 4096;
/// Initial flow-control window of every stream and of the connection (section 6.9.2).
const DEFAULT_WINDOW: i64 = 65_535;
const MAX_WINDOW: i64 = 0x7fff_ffff;
const MAX_STREAM_ID: u32 = 0x7fff_ffff;

const SETTINGS_ENABLE_PUSH: u16 = 2;
const SETTINGS_MAX_CONCURRENT_STREAMS: u16 = 3;
const SETTINGS_INITIAL_WINDOW_SIZE: u16 = 4;
const SETTINGS_MAX_FRAME_SIZE: u16 = 5;
const SETTINGS_MAX_HEADER_LIST_SIZE: u16 = 6;

/// A decoded header field.
pub(super) type Field = (Vec<u8>, Vec<u8>);

/// A response that ended normally: its header fields (headers and trailers, informational
/// responses dropped) and the concatenated DATA payload.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Response {
    pub(super) fields: Vec<Field>,
    pub(super) body: Vec<u8>,
}

/// Why a call, or the whole connection, failed.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Error {
    /// The peer broke the HTTP/2 protocol: the connection is unusable.
    Violation(Violation),
    /// An invalid header block: the connection is unusable.
    Compression(HpackError),
    /// The peer sent more than one of the bounds allows.
    TooLarge(&'static str),
    /// GOAWAY: the stream was not processed, and none will be.
    Unprocessed(ErrorCode),
    /// RST_STREAM on the stream.
    Reset(ErrorCode),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Violation(violation) => write!(f, "HTTP/2 protocol error: {violation}"),
            Error::Compression(error) => write!(f, "HPACK error: {error}"),
            Error::TooLarge(what) => write!(f, "{what} too large"),
            Error::Unprocessed(code) => write!(f, "server sent GOAWAY before the request ({code})"),
            Error::Reset(code) => write!(f, "stream reset by the server ({code})"),
        }
    }
}

impl From<Violation> for Error {
    fn from(violation: Violation) -> Self {
        Error::Violation(violation)
    }
}

impl From<HpackError> for Error {
    fn from(error: HpackError) -> Self {
        Error::Compression(error)
    }
}

fn violation(code: ErrorCode, reason: &'static str) -> Error {
    Violation::new(code, reason).into()
}

fn protocol(reason: &'static str) -> Error {
    violation(ErrorCode::PROTOCOL_ERROR, reason)
}

/// Accounts `flow_len` received DATA bytes and returns the credit to the peer in a
/// WINDOW_UPDATE once half a default window has accumulated. The window is thus replenished
/// long before the peer could exhaust it, and what a misbehaving peer sends beyond it is
/// bounded by [`MAX_RESPONSE_BODY`] and the frame size.
fn consume(out: &mut Vec<u8>, stream: u32, unacked: &mut u32, flow_len: usize) {
    // A frame is at most `MAX_PAYLOAD` bytes.
    *unacked += flow_len as u32;
    if i64::from(*unacked) >= DEFAULT_WINDOW / 2 {
        frame::put_window_update(out, stream, *unacked);
        *unacked = 0;
    }
}

/// Where a stream id stands (section 5.1).
enum StreamState {
    Active,
    /// Used by an earlier request: late frames are still legal and are ignored.
    Closed,
    /// Never opened by this client.
    Idle,
}

/// The request in flight.
struct Call {
    id: u32,
    /// What this client may still send on the stream.
    send_window: i64,
    sent: usize,
    request_complete: bool,
    /// DATA bytes received on the stream and not yet returned to the peer.
    recv_unacked: u32,
    /// Non-informational header blocks received: 1 is the response, 2 the trailers.
    blocks: u8,
    response: Response,
}

/// A header block waiting for its CONTINUATION frames.
struct PartialBlock {
    stream: u32,
    end_stream: bool,
    bytes: Vec<u8>,
}

/// One client connection: preface, SETTINGS, HPACK state and flow control.
pub(super) struct Connection {
    inbuf: Vec<u8>,
    out: Vec<u8>,
    decoder: Decoder,
    initial_window: i64,
    max_streams: u32,
    send_window: i64,
    /// DATA bytes received on the connection and not yet returned to the peer.
    recv_unacked: u32,
    next_stream: u32,
    goaway: bool,
    call: Option<Call>,
    outcome: Option<Result<Response, Error>>,
    partial_block: Option<PartialBlock>,
}

impl Connection {
    /// A connection whose preface and SETTINGS are queued for the first
    /// [`poll_transmit`](Self::poll_transmit).
    pub(super) fn new() -> Self {
        let mut out = frame::PREFACE.to_vec();
        frame::put_settings(
            &mut out,
            &[
                (SETTINGS_ENABLE_PUSH, 0),
                (SETTINGS_MAX_HEADER_LIST_SIZE, MAX_HEADER_LIST as u32),
            ],
        );
        Connection {
            inbuf: Vec::new(),
            out,
            decoder: Decoder::new(HEADER_TABLE_SIZE, MAX_HEADER_LIST),
            initial_window: DEFAULT_WINDOW,
            max_streams: u32::MAX,
            send_window: DEFAULT_WINDOW,
            recv_unacked: 0,
            next_stream: 1,
            goaway: false,
            call: None,
            outcome: None,
            partial_block: None,
        }
    }

    /// Whether a new request may start: no GOAWAY, no request or header block in progress, and
    /// stream ids left.
    pub(super) fn is_reusable(&self) -> bool {
        !self.goaway
            && self.call.is_none()
            && self.partial_block.is_none()
            && self.next_stream <= MAX_STREAM_ID
    }

    /// Opens a stream and queues its HEADERS (`header_block` is HPACK-encoded). The request body
    /// of `body_len` bytes is sent by [`poll_transmit`](Self::poll_transmit) as the windows
    /// allow.
    ///
    /// # Errors
    ///
    /// [`Error::Unprocessed`] when the connection cannot take a request.
    pub(super) fn start_call(&mut self, header_block: &[u8]) -> Result<(), Error> {
        if !self.is_reusable() || self.max_streams == 0 {
            return Err(Error::Unprocessed(ErrorCode::REFUSED_STREAM));
        }
        let id = self.next_stream;
        self.next_stream += 2;
        self.outcome = None;
        self.call = Some(Call {
            id,
            send_window: self.initial_window,
            sent: 0,
            request_complete: false,
            recv_unacked: 0,
            blocks: 0,
            response: Response::default(),
        });
        frame::put_headers(&mut self.out, id, header_block);
        Ok(())
    }

    /// Moves everything to be sent into `buf` (cleared first): queued control frames, then as
    /// much of `body` as the flow-control windows allow. `body` is the whole request body and
    /// must be the same on every call of a request.
    pub(super) fn poll_transmit(&mut self, body: &[u8], buf: &mut Vec<u8>) {
        if let Some(call) = self.call.as_mut() {
            while !call.request_complete {
                let remaining = body.len() - call.sent;
                let credit = self.send_window.min(call.send_window).max(0);
                let n = remaining
                    .min(usize::try_from(credit).unwrap_or(usize::MAX))
                    .min(MAX_PAYLOAD);
                if n == 0 && remaining > 0 {
                    break;
                }
                let end = n == remaining;
                frame::put_data(&mut self.out, call.id, &body[call.sent..call.sent + n], end);
                call.sent += n;
                call.request_complete = end;
                self.send_window -= n as i64;
                call.send_window -= n as i64;
            }
        }
        buf.clear();
        mem::swap(buf, &mut self.out);
    }

    /// The outcome of the request, once it has one.
    pub(super) fn take_outcome(&mut self) -> Option<Result<Response, Error>> {
        self.outcome.take()
    }

    /// Processes bytes received from the peer, which may split or join frames anywhere.
    ///
    /// # Errors
    ///
    /// The peer broke the protocol or a bound: the connection must be dropped.
    pub(super) fn receive(&mut self, data: &[u8]) -> Result<(), Error> {
        if self.inbuf.is_empty() {
            let used = self.process(data)?;
            self.inbuf.extend_from_slice(&data[used..]);
        } else {
            self.inbuf.extend_from_slice(data);
            let buffered = mem::take(&mut self.inbuf);
            let used = self.process(&buffered)?;
            self.inbuf = buffered;
            self.inbuf.drain(..used);
        }
        Ok(())
    }

    /// Handles the complete frames at the start of `buf`; returns how many bytes they took.
    fn process(&mut self, mut buf: &[u8]) -> Result<usize, Error> {
        let total = buf.len();
        while let Some(header) = FrameHeader::parse(buf) {
            if header.len > MAX_PAYLOAD {
                return Err(violation(
                    ErrorCode::FRAME_SIZE_ERROR,
                    "frame larger than 16384 bytes",
                ));
            }
            let Some(rest) = buf.get(HEADER_LEN..) else {
                break;
            };
            let Some((payload, rest)) = rest.split_at_checked(header.len) else {
                break;
            };
            self.handle(Frame::parse(header, payload)?)?;
            buf = rest;
        }
        Ok(total - buf.len())
    }

    fn stream_state(&self, stream: u32) -> StreamState {
        if self.call.as_ref().is_some_and(|call| call.id == stream) {
            StreamState::Active
        } else if stream % 2 == 1 && stream < self.next_stream {
            StreamState::Closed
        } else {
            StreamState::Idle
        }
    }

    fn handle(&mut self, frame: Frame<'_>) -> Result<(), Error> {
        if let Some(partial) = &self.partial_block {
            let continues =
                matches!(frame, Frame::Continuation { stream, .. } if stream == partial.stream);
            if !continues {
                return Err(protocol("frame inside a header block"));
            }
        }
        match frame {
            Frame::Data {
                stream,
                end_stream,
                data,
                flow_len,
            } => self.on_data(stream, end_stream, data, flow_len),
            Frame::Headers {
                stream,
                end_stream,
                end_headers,
                block,
            } => self.on_headers(stream, end_stream, end_headers, block),
            Frame::Continuation {
                end_headers, block, ..
            } => self.on_continuation(end_headers, block),
            Frame::RstStream { stream, code } => self.on_reset(stream, code),
            Frame::Settings { ack, entries } => self.on_settings(ack, &entries),
            Frame::Ping { ack, data } => {
                if !ack {
                    frame::put_ping_ack(&mut self.out, data);
                }
                Ok(())
            }
            Frame::GoAway { last_stream, code } => {
                self.goaway = true;
                if self.call.as_ref().is_some_and(|call| call.id > last_stream) {
                    self.call = None;
                    self.outcome = Some(Err(Error::Unprocessed(code)));
                }
                Ok(())
            }
            Frame::WindowUpdate { stream, increment } => self.on_window_update(stream, increment),
            Frame::Ignored => Ok(()),
        }
    }

    fn on_data(
        &mut self,
        stream: u32,
        end_stream: bool,
        data: &[u8],
        flow_len: usize,
    ) -> Result<(), Error> {
        consume(&mut self.out, 0, &mut self.recv_unacked, flow_len);
        match self.stream_state(stream) {
            StreamState::Idle => Err(protocol("DATA on an idle stream")),
            StreamState::Closed => Ok(()),
            StreamState::Active => {
                let call = self
                    .call
                    .as_mut()
                    .ok_or(protocol("DATA without a request"))?;
                if !end_stream {
                    consume(&mut self.out, stream, &mut call.recv_unacked, flow_len);
                }
                if call.blocks == 0 {
                    return Err(protocol("DATA before the response headers"));
                }
                if call.response.body.len() + data.len() > MAX_RESPONSE_BODY {
                    return Err(Error::TooLarge("response body"));
                }
                call.response.body.extend_from_slice(data);
                if end_stream {
                    self.finish_response();
                }
                Ok(())
            }
        }
    }

    fn on_headers(
        &mut self,
        stream: u32,
        end_stream: bool,
        end_headers: bool,
        block: &[u8],
    ) -> Result<(), Error> {
        if matches!(self.stream_state(stream), StreamState::Idle) {
            return Err(protocol("HEADERS on an idle stream"));
        }
        if end_headers {
            return self.on_header_block(stream, end_stream, block);
        }
        if block.len() > MAX_HEADER_LIST {
            return Err(Error::TooLarge("header block"));
        }
        self.partial_block = Some(PartialBlock {
            stream,
            end_stream,
            bytes: block.to_vec(),
        });
        Ok(())
    }

    fn on_continuation(&mut self, end_headers: bool, block: &[u8]) -> Result<(), Error> {
        let partial = self
            .partial_block
            .as_mut()
            .ok_or(protocol("CONTINUATION without HEADERS"))?;
        if partial.bytes.len() + block.len() > MAX_HEADER_LIST {
            return Err(Error::TooLarge("header block"));
        }
        partial.bytes.extend_from_slice(block);
        if !end_headers {
            return Ok(());
        }
        if let Some(PartialBlock {
            stream,
            end_stream,
            bytes,
        }) = self.partial_block.take()
        {
            self.on_header_block(stream, end_stream, &bytes)?;
        }
        Ok(())
    }

    /// Decodes a complete header block. Blocks of streams that are no longer active are decoded
    /// too: the HPACK table is connection state and must stay in step with the peer's.
    fn on_header_block(
        &mut self,
        stream: u32,
        end_stream: bool,
        block: &[u8],
    ) -> Result<(), Error> {
        let Some(call) = self.call.as_mut().filter(|call| call.id == stream) else {
            self.decoder.decode(block, |_, _| {})?;
            return Ok(());
        };
        let mark = call.response.fields.len();
        self.decoder.decode(block, |name, value| {
            call.response.fields.push((name.to_vec(), value.to_vec()))
        })?;
        let informational = call.response.fields[mark..]
            .first()
            .is_some_and(|(name, value)| name == b":status" && value.starts_with(b"1"));
        if informational {
            if end_stream {
                return Err(protocol("informational response with END_STREAM"));
            }
            call.response.fields.truncate(mark);
            return Ok(());
        }
        call.blocks += 1;
        match (call.blocks, end_stream) {
            (_, true) => self.finish_response(),
            (1, false) => {}
            _ => return Err(protocol("trailers without END_STREAM")),
        }
        Ok(())
    }

    /// The server ended the stream. If the request is still being sent, stop it the way
    /// grpc-go does: RST_STREAM with NO_ERROR.
    fn finish_response(&mut self) {
        let Some(call) = self.call.take() else {
            return;
        };
        if !call.request_complete {
            frame::put_rst_stream(&mut self.out, call.id, ErrorCode::NO_ERROR);
        }
        self.outcome = Some(Ok(call.response));
    }

    fn on_reset(&mut self, stream: u32, code: ErrorCode) -> Result<(), Error> {
        match self.stream_state(stream) {
            StreamState::Idle => return Err(protocol("RST_STREAM on an idle stream")),
            StreamState::Closed => {}
            StreamState::Active => {
                self.call = None;
                self.outcome = Some(Err(Error::Reset(code)));
            }
        }
        Ok(())
    }

    fn on_window_update(&mut self, stream: u32, increment: u32) -> Result<(), Error> {
        let increment = i64::from(increment);
        let overflow = || {
            violation(
                ErrorCode::FLOW_CONTROL_ERROR,
                "flow-control window above 2^31-1",
            )
        };
        if stream == 0 {
            self.send_window += increment;
            if self.send_window > MAX_WINDOW {
                return Err(overflow());
            }
            return Ok(());
        }
        match (self.stream_state(stream), self.call.as_mut()) {
            (StreamState::Active, Some(call)) => {
                call.send_window += increment;
                if call.send_window > MAX_WINDOW {
                    return Err(overflow());
                }
            }
            (StreamState::Idle, _) => return Err(protocol("WINDOW_UPDATE on an idle stream")),
            _ => {}
        }
        Ok(())
    }

    fn on_settings(&mut self, ack: bool, entries: &[(u16, u32)]) -> Result<(), Error> {
        if ack {
            return Ok(());
        }
        for &(id, value) in entries {
            match id {
                SETTINGS_ENABLE_PUSH if value > 1 => return Err(protocol("ENABLE_PUSH above 1")),
                SETTINGS_MAX_CONCURRENT_STREAMS => self.max_streams = value,
                SETTINGS_INITIAL_WINDOW_SIZE => {
                    let value = i64::from(value);
                    if value > MAX_WINDOW {
                        return Err(violation(
                            ErrorCode::FLOW_CONTROL_ERROR,
                            "INITIAL_WINDOW_SIZE above 2^31-1",
                        ));
                    }
                    // The window of the open stream moves by the difference (section 6.9.2).
                    if let Some(call) = self.call.as_mut() {
                        call.send_window += value - self.initial_window;
                        if call.send_window > MAX_WINDOW {
                            return Err(violation(
                                ErrorCode::FLOW_CONTROL_ERROR,
                                "stream window above 2^31-1",
                            ));
                        }
                    }
                    self.initial_window = value;
                }
                SETTINGS_MAX_FRAME_SIZE if !(16_384..=0xff_ffff).contains(&value) => {
                    return Err(protocol("MAX_FRAME_SIZE out of range"));
                }
                _ => {}
            }
        }
        frame::put_settings_ack(&mut self.out);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
