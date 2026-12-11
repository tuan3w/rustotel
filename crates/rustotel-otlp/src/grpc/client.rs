//! A unary gRPC client over [`Connection`]: the blocking driver on a `TcpStream`, the request
//! headers and the reading of the response (PROTOCOL-HTTP2.md).

use super::conn::{Connection, Error as H2Error, Response};
use super::frame::ErrorCode;
use super::hpack::encoder::{index, put_indexed, put_literal, Name};
use super::status::{self, Code, Status};
use crate::net;
use std::io;
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// Path of `TraceService.Export` (`opentelemetry/proto/collector/trace/v1/trace_service.proto`).
const EXPORT_PATH: &str = "/opentelemetry.proto.collector.trace.v1.TraceService/Export";
const READ_CHUNK: usize = 16 * 1024;

/// Where to connect and what to put in `:authority`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) authority: String,
}

/// Header names this client sets itself. Configured metadata with one of these names is
/// accepted and not forwarded, like the stock exporter, which drops reserved metadata.
pub(super) const RESERVED_METADATA: [&str; 6] = [
    "content-type",
    "te",
    "user-agent",
    "grpc-timeout",
    "grpc-encoding",
    "grpc-accept-encoding",
];

/// Names whose values must not enter intermediaries' header tables (RFC 7541 section 7.1.3).
const SENSITIVE: [&str; 3] = ["authorization", "proxy-authorization", "cookie"];

/// The HPACK block of the headers every request of a channel shares. `grpc-timeout`, the one
/// that changes per call, is appended by [`timeout_field`].
pub(super) fn request_headers(
    target: &Target,
    user_agent: &str,
    gzip: bool,
    metadata: &[(String, String)],
) -> Vec<u8> {
    let mut block = Vec::new();
    put_indexed(&mut block, index::METHOD_POST);
    put_indexed(&mut block, index::SCHEME_HTTP);
    put_literal(
        &mut block,
        Name::Indexed(index::PATH),
        EXPORT_PATH.as_bytes(),
        false,
    );
    put_literal(
        &mut block,
        Name::Indexed(index::AUTHORITY),
        target.authority.as_bytes(),
        false,
    );
    put_literal(
        &mut block,
        Name::Indexed(index::CONTENT_TYPE),
        b"application/grpc",
        false,
    );
    put_literal(
        &mut block,
        Name::Indexed(index::USER_AGENT),
        user_agent.as_bytes(),
        false,
    );
    put_literal(&mut block, Name::Literal(b"te"), b"trailers", false);
    if gzip {
        put_literal(&mut block, Name::Literal(b"grpc-encoding"), b"gzip", false);
    }
    // The response is never decompressed here, so only the identity encoding is acceptable.
    put_literal(
        &mut block,
        Name::Literal(b"grpc-accept-encoding"),
        b"identity",
        false,
    );
    for (name, value) in metadata {
        if RESERVED_METADATA.contains(&name.as_str()) {
            continue;
        }
        let sensitive = SENSITIVE.contains(&name.as_str());
        if name.ends_with("-bin") {
            let encoded = base64_unpadded(value.as_bytes());
            put_literal(
                &mut block,
                Name::Literal(name.as_bytes()),
                encoded.as_bytes(),
                sensitive,
            );
        } else {
            put_literal(
                &mut block,
                Name::Literal(name.as_bytes()),
                value.as_bytes(),
                sensitive,
            );
        }
    }
    block
}

/// Base64 without padding, how `-bin` metadata values are sent (PROTOCOL-HTTP2.md).
fn base64_unpadded(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let packed =
            chunk.iter().fold(0u32, |acc, &b| acc << 8 | u32::from(b)) << (8 * (3 - chunk.len()));
        for symbol in 0..=chunk.len() {
            out.push(char::from(
                ALPHABET[(packed >> (18 - 6 * symbol) & 63) as usize],
            ));
        }
    }
    out
}

/// The `grpc-timeout` value for `remaining`: at most 8 digits and a unit, in the finest unit
/// that fits, rounding up like grpc-go's `encodeTimeout`.
fn grpc_timeout(remaining: Duration) -> String {
    const UNITS: [(u128, char); 6] = [
        (1, 'n'),
        (1_000, 'u'),
        (1_000_000, 'm'),
        (1_000_000_000, 'S'),
        (60_000_000_000, 'M'),
        (3_600_000_000_000, 'H'),
    ];
    let nanos = remaining.as_nanos();
    for (per_unit, unit) in UNITS {
        let amount = nanos.div_ceil(per_unit);
        if amount <= 99_999_999 {
            return format!("{amount}{unit}");
        }
    }
    "99999999H".to_owned()
}

fn timeout_field(remaining: Duration) -> Vec<u8> {
    let mut field = Vec::new();
    put_literal(
        &mut field,
        Name::Literal(b"grpc-timeout"),
        grpc_timeout(remaining).as_bytes(),
        false,
    );
    field
}

/// Why a call ended before the server's status arrived.
#[derive(Debug)]
enum CallError {
    Io(io::Error),
    /// The server closed the connection without finishing the call.
    Closed,
    Http2(H2Error),
}

impl CallError {
    /// The call may not have reached the server's handler, or the idle connection was stale:
    /// worth one immediate retry on a fresh connection.
    fn is_stale_connection(&self) -> bool {
        match self {
            CallError::Io(error) => !is_timeout(error),
            CallError::Closed => true,
            CallError::Http2(error) => matches!(
                error,
                H2Error::Unprocessed(_) | H2Error::Reset(ErrorCode::REFUSED_STREAM)
            ),
        }
    }
}

impl From<io::Error> for CallError {
    fn from(error: io::Error) -> Self {
        CallError::Io(error)
    }
}

impl From<H2Error> for CallError {
    fn from(error: H2Error) -> Self {
        CallError::Http2(error)
    }
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// The gRPC status of a failure that happened before the server answered (grpc-go's
/// `http2ErrConvTab` for resets; connection failures are `UNAVAILABLE`).
fn status_of(error: CallError) -> Status {
    match error {
        CallError::Io(error) if is_timeout(&error) => {
            Status::new(Code::DeadlineExceeded, "Deadline Exceeded")
        }
        CallError::Io(error) => {
            Status::new(Code::Unavailable, format!("connection error: {error}"))
        }
        CallError::Closed => Status::new(Code::Unavailable, "connection closed by the server"),
        CallError::Http2(error) => {
            let code = match &error {
                H2Error::Reset(code) => reset_code(*code),
                H2Error::TooLarge(_) => Code::ResourceExhausted,
                _ => Code::Unavailable,
            };
            Status::new(code, error.to_string())
        }
    }
}

fn reset_code(code: ErrorCode) -> Code {
    match code {
        ErrorCode::REFUSED_STREAM => Code::Unavailable,
        ErrorCode::CANCEL => Code::Cancelled,
        ErrorCode::FLOW_CONTROL_ERROR | ErrorCode::ENHANCE_YOUR_CALM => Code::ResourceExhausted,
        ErrorCode::INADEQUATE_SECURITY => Code::PermissionDenied,
        ErrorCode(0..=13) => Code::Internal,
        ErrorCode(_) => Code::Unknown,
    }
}

/// A TCP connection with its HTTP/2 state.
struct Link {
    stream: TcpStream,
    conn: Connection,
    scratch: Vec<u8>,
}

impl Link {
    fn connect(target: &Target, deadline: Instant) -> io::Result<Link> {
        let stream = net::connect(&target.host, target.port, deadline)?;
        // Latency only: a failure to set it must not fail the export.
        let _ = stream.set_nodelay(true);
        Ok(Link {
            stream,
            conn: Connection::new(),
            scratch: vec![0; READ_CHUNK],
        })
    }

    /// Takes in what the peer sent while the connection was idle (PING, SETTINGS, GOAWAY, EOF)
    /// and reports whether the connection can carry a request.
    fn is_usable(&mut self) -> bool {
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let open = loop {
            match io::Read::read(&mut self.stream, &mut self.scratch) {
                Ok(0) => break false,
                Ok(n) => {
                    if self.conn.receive(&self.scratch[..n]).is_err() {
                        break false;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break true,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break false,
            }
        };
        open && self.stream.set_nonblocking(false).is_ok() && self.conn.is_reusable()
    }

    fn call(
        &mut self,
        headers: &[u8],
        message: &[u8],
        out: &mut Vec<u8>,
        deadline: Instant,
    ) -> Result<Response, CallError> {
        let remaining = net::time_left(deadline)?;
        let mut block = headers.to_vec();
        block.extend_from_slice(&timeout_field(remaining));
        self.conn.start_call(&block)?;
        loop {
            self.conn.poll_transmit(message, out);
            net::write_all(&mut self.stream, out, deadline)?;
            if let Some(outcome) = self.conn.take_outcome() {
                return Ok(outcome?);
            }
            let n = net::read_some(&mut self.stream, &mut self.scratch, deadline)?;
            if n == 0 {
                return Err(CallError::Closed);
            }
            self.conn.receive(&self.scratch[..n])?;
        }
    }
}

/// A lazily connected channel to one server that reuses its connection between calls.
pub(super) struct Channel {
    target: Target,
    headers: Vec<u8>,
    link: Option<Link>,
    out: Vec<u8>,
}

impl Channel {
    pub(super) fn new(target: Target, headers: Vec<u8>) -> Self {
        Channel {
            target,
            headers,
            link: None,
            out: Vec::new(),
        }
    }

    /// Drops the connection (shutdown, or the socket now belongs to the parent after a `fork`).
    pub(super) fn disconnect(&mut self) {
        self.link = None;
    }

    /// Calls `Export` with `message` (already length-prefixed) and returns the response
    /// message. A call that fails on a connection reused after idling is repeated once on a
    /// fresh one: the server may have closed it, or sent GOAWAY, in the meantime.
    ///
    /// # Errors
    ///
    /// The call's [`Status`] when it is not `OK`, including failures to reach the server.
    pub(super) fn unary(&mut self, message: &[u8], deadline: Instant) -> Result<Vec<u8>, Status> {
        let idle = self
            .link
            .take()
            .and_then(|mut link| link.is_usable().then_some(link));
        if let Some(link) = idle {
            match self.exchange(link, message, deadline) {
                Err(error) if error.is_stale_connection() => {}
                outcome => return interpret(outcome.map_err(status_of)?),
            }
        }
        let link = Link::connect(&self.target, deadline).map_err(|e| self.connect_status(&e))?;
        interpret(self.exchange(link, message, deadline).map_err(status_of)?)
    }

    fn connect_status(&self, error: &io::Error) -> Status {
        if is_timeout(error) {
            Status::new(Code::DeadlineExceeded, "Deadline Exceeded")
        } else {
            Status::new(
                Code::Unavailable,
                format!("failed to connect to {}: {error}", self.target.authority),
            )
        }
    }

    fn exchange(
        &mut self,
        mut link: Link,
        message: &[u8],
        deadline: Instant,
    ) -> Result<Response, CallError> {
        let response = link.call(&self.headers, message, &mut self.out, deadline)?;
        if link.conn.is_reusable() {
            self.link = Some(link);
        }
        Ok(response)
    }
}

fn field<'a>(response: &'a Response, name: &str) -> Option<&'a [u8]> {
    response
        .fields
        .iter()
        .find(|(n, _)| n == name.as_bytes())
        .map(|(_, value)| value.as_slice())
}

/// grpc-go's `HTTPStatusConvTab` (and its fallback) for responses that are not gRPC.
fn status_of_http(http_status: Option<&[u8]>) -> Code {
    match http_status {
        Some(b"400") => Code::Internal,
        Some(b"401") => Code::Unauthenticated,
        Some(b"403") => Code::PermissionDenied,
        Some(b"404") => Code::Unimplemented,
        Some(b"429" | b"502" | b"503" | b"504") => Code::Unavailable,
        _ => Code::Unknown,
    }
}

/// Reads the gRPC status out of a finished response and, for `OK`, returns the one message.
fn interpret(response: Response) -> Result<Vec<u8>, Status> {
    let is_grpc = field(&response, "content-type")
        .is_some_and(|ct| ct.len() >= 16 && ct[..16].eq_ignore_ascii_case(b"application/grpc"));
    if !is_grpc {
        let http = field(&response, ":status");
        let shown = http.map(String::from_utf8_lossy);
        return Err(Status::new(
            status_of_http(http),
            format!(
                "unexpected HTTP status {} or content-type from the server",
                shown.as_deref().unwrap_or("(none)")
            ),
        ));
    }
    let code = match field(&response, "grpc-status") {
        None => return Err(Status::new(Code::Unknown, "the server sent no grpc-status")),
        Some(raw) => std::str::from_utf8(raw)
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .map(Code::from_number)
            .ok_or_else(|| Status::new(Code::Unknown, "malformed grpc-status"))?,
    };
    if code != Code::Ok {
        let message = field(&response, "grpc-message")
            .map(status::decode_message)
            .unwrap_or_default();
        let retry_delay = status::retry_delay(field(&response, "google.rpc.retryinfo-bin"));
        return Err(Status {
            code,
            message,
            retry_delay,
        });
    }
    one_message(&response.body)
}

/// The single length-prefixed message of a unary response (an absent one is accepted: the
/// status already said `OK`).
fn one_message(body: &[u8]) -> Result<Vec<u8>, Status> {
    let malformed = |what: &str| Status::new(Code::Internal, format!("malformed response: {what}"));
    if body.is_empty() {
        return Ok(Vec::new());
    }
    let (&[compressed, l0, l1, l2, l3], rest) = body
        .split_first_chunk()
        .ok_or_else(|| malformed("truncated message prefix"))?;
    if compressed != 0 {
        return Err(malformed(
            "compressed message, but only identity was accepted",
        ));
    }
    let len = u32::from_be_bytes([l0, l1, l2, l3]) as usize;
    if rest.len() != len {
        return Err(malformed("message length does not match the body"));
    }
    Ok(rest.to_vec())
}

#[cfg(test)]
mod tests;
