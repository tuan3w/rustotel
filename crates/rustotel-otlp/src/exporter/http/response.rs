// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Reading one HTTP/1.1 response off a [`Conn`]: head parsing and body framing.
//!
//! The exporter only needs the status and reason phrase, so bodies are drained and discarded.
//! A server controls every length in the response, hence the hard limits: header count, line
//! length (in `Conn`), total body bytes, and the caller's deadline on every read.

use super::connection::Conn;
use super::{ErrorKind, HttpError};
use std::io;
use std::time::Instant;

/// `http.client._MAXHEADERS`-style cap on response header lines.
const MAX_HEADERS: usize = 200;
/// Most body bytes (declared by `Content-Length` or chunk sizes, or received until close) a
/// response may carry before it is rejected. OTLP responses are a few bytes.
const MAX_BODY_BYTES: u64 = 16 * 1024 * 1024;

/// The part of a response the exporter looks at.
#[derive(Debug, Default)]
pub(in crate::exporter) struct Response {
    pub(in crate::exporter) status: u16,
    pub(in crate::exporter) reason: String,
    /// The `Retry-After` header; repeated headers are joined with `, ` like the header mapping
    /// of `requests`.
    pub(in crate::exporter) retry_after: Option<String>,
}

/// Response headers that decide how the body is framed and whether the connection survives,
/// and the one the retry policy reads.
#[derive(Default)]
struct Framing {
    content_length: Option<u64>,
    chunked: bool,
    close: bool,
    keep_alive: bool,
    retry_after: Option<String>,
}

struct Head {
    status: u16,
    reason: String,
    http11: bool,
    framing: Framing,
}

fn connection_error(message: impl Into<String>) -> HttpError {
    HttpError::new(ErrorKind::Connection, message)
}

fn other_error(message: impl Into<String>) -> HttpError {
    HttpError::new(ErrorKind::Other, message)
}

/// One line of the head. An early EOF or a reset in the head is `RemoteDisconnected`: a
/// `ConnectionError` for `requests`.
fn read_head_line(
    conn: &mut Conn,
    deadline: Instant,
    context: &str,
    eof_message: &str,
) -> Result<String, HttpError> {
    match conn.read_line(deadline) {
        Ok(Some(line)) => Ok(line),
        Ok(None) => Err(connection_error(eof_message)),
        Err(e) => Err(HttpError::from_io(ErrorKind::Connection, context, &e)),
    }
}

/// `HTTP/x.y SSS reason` into (is HTTP/1.1 or later, status, reason).
fn parse_status_line(line: &str) -> Option<(bool, u16, String)> {
    let mut parts = line.splitn(3, ' ');
    let version = parts.next().filter(|v| v.starts_with("HTTP/"))?;
    let status = parts
        .next()
        .filter(|s| s.len() == 3)
        .and_then(|s| s.parse().ok())?;
    let reason = parts.next().unwrap_or("").trim().to_owned();
    Some((
        version != "HTTP/1.0" && version != "HTTP/0.9",
        status,
        reason,
    ))
}

impl Framing {
    fn apply_header(&mut self, name: &str, value: &str) {
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => self.content_length = value.parse().ok(),
            "transfer-encoding" => {
                self.chunked = value
                    .rsplit(',')
                    .next()
                    .is_some_and(|coding| coding.trim().eq_ignore_ascii_case("chunked"));
            }
            "connection" => {
                for token in value.split(',') {
                    match token.trim().to_ascii_lowercase().as_str() {
                        "close" => self.close = true,
                        "keep-alive" => self.keep_alive = true,
                        _ => {}
                    }
                }
            }
            "retry-after" => match &mut self.retry_after {
                Some(joined) => {
                    joined.push_str(", ");
                    joined.push_str(value);
                }
                None => self.retry_after = Some(value.to_owned()),
            },
            _ => {}
        }
    }
}

fn read_head(conn: &mut Conn, deadline: Instant) -> Result<Head, HttpError> {
    let status_line = read_head_line(
        conn,
        deadline,
        "reading the response",
        "Connection aborted: remote end closed connection without response",
    )?;
    let (http11, status, reason) = parse_status_line(&status_line).ok_or_else(|| {
        connection_error(format!(
            "Connection aborted: bad status line '{status_line}'"
        ))
    })?;
    let mut framing = Framing::default();
    let mut header_count = 0;
    loop {
        let line = read_head_line(
            conn,
            deadline,
            "reading the response headers",
            "Connection aborted: connection closed inside response headers",
        )?;
        if line.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_HEADERS {
            return Err(other_error("got more than 200 headers"));
        }
        if let Some((name, value)) = line.split_once(':') {
            framing.apply_header(name, value.trim());
        }
    }
    Ok(Head {
        status,
        reason,
        http11,
        framing,
    })
}

/// Drains the body bounded by [`MAX_BODY_BYTES`] in total.
struct BodyDrain<'a> {
    conn: &'a mut Conn,
    deadline: Instant,
    budget: u64,
}

impl BodyDrain<'_> {
    fn io_error(e: &io::Error) -> HttpError {
        HttpError::from_io(ErrorKind::Other, "reading the response body", e)
    }

    fn line(&mut self, eof_message: &str) -> Result<String, HttpError> {
        match self.conn.read_line(self.deadline) {
            Ok(Some(line)) => Ok(line),
            Ok(None) => Err(other_error(eof_message)),
            Err(e) => Err(Self::io_error(&e)),
        }
    }

    /// Discards `n` bytes of the body, charging them to the budget.
    fn skip(&mut self, n: u64) -> Result<(), HttpError> {
        self.budget = self
            .budget
            .checked_sub(n)
            .ok_or_else(|| other_error("response body too large"))?;
        self.conn
            .skip(n, self.deadline)
            .map_err(|e| Self::io_error(&e))
    }

    fn until_close(&mut self) -> Result<(), HttpError> {
        self.conn
            .skip_to_eof(self.budget, self.deadline)
            .map_err(|e| Self::io_error(&e))
    }

    /// `Transfer-Encoding: chunked`: chunk extensions are ignored, trailers are discarded.
    fn chunked(&mut self) -> Result<(), HttpError> {
        loop {
            let size_line = self.line("connection closed inside chunked body")?;
            let size = parse_chunk_size(&size_line)?;
            if size == 0 {
                return self.trailers();
            }
            self.skip(size)?;
            if !self
                .line("connection closed inside chunked body")?
                .is_empty()
            {
                return Err(other_error("missing CRLF after chunk"));
            }
        }
    }

    fn trailers(&mut self) -> Result<(), HttpError> {
        for _ in 0..=MAX_HEADERS {
            if self
                .line("connection closed inside chunked trailers")?
                .is_empty()
            {
                return Ok(());
            }
        }
        Err(other_error("got more than 200 headers"))
    }
}

/// The hex size of a chunk-size line (`1a2b;extension`). Only hex digits are accepted: no
/// sign, no whitespace inside, and the value must fit a `u64`.
fn parse_chunk_size(line: &str) -> Result<u64, HttpError> {
    let digits = line.split(';').next().unwrap_or("").trim();
    let invalid = || other_error(format!("invalid chunk size '{digits}'"));
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    u64::from_str_radix(digits, 16).map_err(|_| invalid())
}

/// Consumes one complete response (skipping interim `1xx` ones) and reports whether the
/// connection may carry another request. Request writing is the caller's business.
pub(super) fn read_response(
    conn: &mut Conn,
    deadline: Instant,
) -> Result<(Response, bool), HttpError> {
    loop {
        let Head {
            status,
            reason,
            http11,
            framing,
        } = read_head(conn, deadline)?;
        if (100..200).contains(&status) && status != 101 {
            continue;
        }
        let keeps_alive = if http11 {
            !framing.close
        } else {
            framing.keep_alive && !framing.close
        };
        let mut body = BodyDrain {
            conn,
            deadline,
            budget: MAX_BODY_BYTES,
        };
        let bodyless = matches!(status, 101 | 204 | 304);
        let self_delimited = match (bodyless, framing.chunked, framing.content_length) {
            (true, _, _) => true,
            (false, true, _) => body.chunked().map(|()| true)?,
            (false, false, Some(length)) => body.skip(length).map(|()| true)?,
            (false, false, None) => body.until_close().map(|()| false)?,
        };
        let reusable = keeps_alive && self_delimited && !conn.has_unread();
        let response = Response {
            status,
            reason,
            retry_after: framing.retry_after,
        };
        return Ok((response, reusable));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::Duration;

    /// A connection to a server that writes `script` (a closure receiving the server socket).
    fn serve(script: impl FnOnce(TcpStream) + Send + 'static) -> Conn {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || script(listener.accept().unwrap().0));
        Conn::new(TcpStream::connect(addr).unwrap())
    }

    fn read(conn: &mut Conn, timeout: Duration) -> Result<(Response, bool), HttpError> {
        read_response(conn, Instant::now() + timeout)
    }

    fn raw(bytes: impl AsRef<[u8]>) -> Conn {
        let bytes = bytes.as_ref().to_vec();
        serve(move |mut s| {
            s.write_all(&bytes).unwrap();
            thread::sleep(Duration::from_millis(300));
        })
    }

    #[test]
    fn content_length_and_chunked_bodies_are_framed() {
        let mut conn = raw(b"HTTP/1.1 202 Accepted\r\nContent-Length: 3\r\n\r\nabc");
        let (response, reusable) = read(&mut conn, Duration::from_secs(2)).unwrap();
        assert_eq!(
            (response.status, response.reason.as_str(), reusable),
            (202, "Accepted", true)
        );

        let mut conn = raw(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3;ext=1\r\nabc\r\nA\r\n0123456789\r\n0\r\nTrailer: x\r\n\r\n",
        );
        let (response, reusable) = read(&mut conn, Duration::from_secs(2)).unwrap();
        assert_eq!((response.status, reusable), (200, true));
    }

    #[test]
    fn oversized_declared_bodies_are_rejected_without_reading_them() {
        for head in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 18446744073709551615\r\n\r\n"[..],
            b"HTTP/1.1 200 OK\r\nContent-Length: 16777217\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1000001\r\n",
        ] {
            let mut conn = raw(head);
            let started = Instant::now();
            let error = read(&mut conn, Duration::from_secs(5)).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Other, "{}", error.message);
            assert!(error.message.contains("too large"), "{}", error.message);
            assert!(started.elapsed() < Duration::from_secs(1));
        }
    }

    #[test]
    fn malformed_chunk_sizes_are_rejected() {
        for size in ["+5", "-1", "", " ", "0x5", "5 5", "fffffffffffffffff", "g"] {
            let head = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{size}\r\n");
            let error = read(&mut raw(head), Duration::from_secs(2)).unwrap_err();
            assert!(
                error.message.contains("invalid chunk size"),
                "{size:?}: {}",
                error.message
            );
        }
    }

    #[test]
    fn endless_close_delimited_body_is_cut_off() {
        let mut conn = serve(|mut s| {
            let block = [b'x'; 64 * 1024];
            let _ = s.write_all(b"HTTP/1.0 200 OK\r\n\r\n");
            while s.write_all(&block).is_ok() {}
        });
        let error = read(&mut conn, Duration::from_secs(20)).unwrap_err();
        assert!(error.message.contains("too large"), "{}", error.message);
    }

    #[test]
    fn dripping_server_hits_the_overall_deadline() {
        let mut conn = serve(|mut s| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nX-Drip: ");
            while s.write_all(b"x").is_ok() {
                thread::sleep(Duration::from_millis(20));
            }
        });
        let started = Instant::now();
        let error = read(&mut conn, Duration::from_millis(300)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Timeout, "{}", error.message);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn header_flood_and_bad_status_lines_are_rejected() {
        let flood = format!("HTTP/1.1 200 OK\r\n{}\r\n", "A: b\r\n".repeat(201));
        let error = read(&mut raw(&flood), Duration::from_secs(2)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Other);

        for line in [
            &b"garbage\r\n\r\n"[..],
            b"HTTP/1.1 20 OK\r\n\r\n",
            b"HTTP/1.1\r\n\r\n",
        ] {
            let error = read(&mut raw(line), Duration::from_secs(2)).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Connection, "{}", error.message);
        }
    }
}
