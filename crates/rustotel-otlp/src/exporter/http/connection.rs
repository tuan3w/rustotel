// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! A buffered TCP connection whose every blocking operation honours an overall deadline.

use super::{ErrorKind, HttpError};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Longest accepted line of a response head or chunked framing.
const MAX_LINE_BYTES: usize = 64 * 1024;
/// Consumed bytes after which the read buffer is compacted.
const COMPACT_THRESHOLD: usize = 32 * 1024;
const READ_CHUNK: usize = 16 * 1024;

/// Time left until `deadline`; a timeout error once it has passed. `set_*_timeout` rejects a
/// zero duration, so the caller must never see one.
fn time_left(deadline: Instant) -> io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(io::Error::new(io::ErrorKind::TimedOut, "deadline exceeded"))
    } else {
        Ok(left)
    }
}

/// Opens a TCP connection to the first resolved address that accepts one in time. The whole
/// attempt (all addresses) is bounded by `deadline`.
pub(super) fn connect(host: &str, port: u16, deadline: Instant) -> Result<TcpStream, HttpError> {
    let connection_error = |message: String| HttpError::new(ErrorKind::Connection, message);
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| connection_error(format!("could not resolve {host}: {e}")))?
        .collect();
    let mut last_error = None;
    for addr in addrs {
        let timeout = time_left(deadline)
            .map_err(|e| HttpError::from_io(ErrorKind::Connection, "connecting", &e))?;
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(e) => last_error = Some(format!("connection to {addr} failed: {e}")),
        }
    }
    Err(connection_error(
        last_error.unwrap_or_else(|| format!("no address for {host}")),
    ))
}

/// A keep-alive connection plus its read buffer; `buf[start..]` is received but unconsumed.
pub(super) struct Conn {
    stream: TcpStream,
    buf: Vec<u8>,
    start: usize,
}

impl Conn {
    pub(super) fn new(stream: TcpStream) -> Self {
        // Only latency: a failure to set it must not fail the export.
        let _ = stream.set_nodelay(true);
        Conn {
            stream,
            buf: Vec::new(),
            start: 0,
        }
    }

    /// Is the idle connection still usable (urllib3 `is_connection_dropped`)? A readable idle
    /// socket means the peer closed it or sent unsolicited bytes.
    pub(super) fn is_alive(&mut self) -> bool {
        if self.start != self.buf.len() || self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut probe = [0u8; 1];
        let idle =
            matches!(self.stream.peek(&mut probe), Err(e) if e.kind() == io::ErrorKind::WouldBlock);
        idle && self.stream.set_nonblocking(false).is_ok()
    }

    /// True when received bytes are left over after a response (the connection is out of sync).
    pub(super) fn has_unread(&self) -> bool {
        self.start != self.buf.len()
    }

    /// Writes all of `data`, each `write` bounded by what is left of `deadline`.
    pub(super) fn write_all(&mut self, mut data: &[u8], deadline: Instant) -> io::Result<()> {
        while !data.is_empty() {
            self.stream.set_write_timeout(Some(time_left(deadline)?))?;
            match self.stream.write(data) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => data = &data[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Reads more bytes into the buffer, waiting at most until `deadline`. `Ok(0)` is EOF.
    fn fill(&mut self, deadline: Instant) -> io::Result<usize> {
        if self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        } else if self.start > COMPACT_THRESHOLD {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        let old = self.buf.len();
        self.buf.resize(old + READ_CHUNK, 0);
        loop {
            let read = time_left(deadline)
                .and_then(|left| self.stream.set_read_timeout(Some(left)))
                .and_then(|()| self.stream.read(&mut self.buf[old..]));
            match read {
                Ok(n) => {
                    self.buf.truncate(old + n);
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.buf.truncate(old);
                    return Err(e);
                }
            }
        }
    }

    fn available(&self) -> &[u8] {
        &self.buf[self.start..]
    }

    /// Reads one line without its terminator; `None` on EOF before a full line. Lines longer
    /// than [`MAX_LINE_BYTES`] are `InvalidData`.
    pub(super) fn read_line(&mut self, deadline: Instant) -> io::Result<Option<String>> {
        let mut scanned = 0;
        loop {
            if let Some(i) = self.available()[scanned..].iter().position(|&b| b == b'\n') {
                let end = scanned + i;
                let line = &self.available()[..end];
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                let line = String::from_utf8_lossy(line).into_owned();
                self.start += end + 1;
                return Ok(Some(line));
            }
            scanned = self.available().len();
            if scanned > MAX_LINE_BYTES {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
            }
            if self.fill(deadline)? == 0 {
                return Ok(None);
            }
        }
    }

    /// Discards `n` body bytes.
    pub(super) fn skip(&mut self, mut n: u64, deadline: Instant) -> io::Result<()> {
        while n > 0 {
            if self.available().is_empty() && self.fill(deadline)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "connection closed before the body ended",
                ));
            }
            let take = self
                .available()
                .len()
                .min(usize::try_from(n).unwrap_or(usize::MAX));
            self.start += take;
            n -= take as u64;
        }
        Ok(())
    }

    /// Discards everything until EOF, failing once more than `limit` bytes arrived.
    pub(super) fn skip_to_eof(&mut self, limit: u64, deadline: Instant) -> io::Result<()> {
        let mut seen: u64 = 0;
        loop {
            seen += self.available().len() as u64;
            self.start = self.buf.len();
            if seen > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "response body too large",
                ));
            }
            if self.fill(deadline)? == 0 {
                return Ok(());
            }
        }
    }
}
