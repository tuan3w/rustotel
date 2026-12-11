// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! The minimal keep-alive HTTP/1.1 client the exporter POSTs with, standing in for
//! `requests`/`urllib3` behind `RequestsHTTPTransport`
//! (`opentelemetry-exporter-http-transport`).
//!
//! * [`connection`]: a TCP stream with a read buffer; every blocking call is bounded by a
//!   deadline.
//! * [`response`]: parses one response (status line, headers, any of the body framings) and
//!   discards the body, within hard size limits.
//! * [`transport`]: assembles the request and reuses or replaces the idle connection.

mod connection;
mod response;
mod transport;

use std::io;
use std::time::Duration;

pub(super) use response::Response;
pub(super) use transport::Transport;

/// `BaseHTTPTransport`: one POST of the exporter, the seam between the retry policy and the
/// wire.
pub(super) trait Post {
    /// `BaseHTTPTransport.request("POST", ...)`: one attempt within `timeout`.
    fn post(&mut self, body: &[u8], timeout: Duration) -> Result<Response, HttpError>;

    /// `BaseHTTPTransport.close`: drops the idle connection (shutdown, or the socket now belongs
    /// to the parent process after a `fork`).
    fn disconnect(&mut self);
}

/// Which `requests` exceptions the Python retry logic reacts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ErrorKind {
    /// `requests.exceptions.ConnectionError` (connect failure or timeout, reset, remote closed
    /// before a response, malformed status line).
    Connection,
    /// `ReadTimeout` or another `Timeout`.
    Timeout,
    /// Any other `RequestException` (malformed or oversized response, error while reading the
    /// body) or an error before the request is sent.
    Other,
}

impl ErrorKind {
    /// `RequestsHTTPTransport.is_connection_error`: `ConnectionError`, `ConnectTimeout`,
    /// `ReadTimeout`, `Timeout`, `SSLError` and `ProxyError`, which are retried (the TLS and
    /// proxy ones cannot occur here).
    pub(super) fn is_connection_error(self) -> bool {
        matches!(self, ErrorKind::Connection | ErrorKind::Timeout)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct HttpError {
    pub(super) kind: ErrorKind,
    pub(super) message: String,
}

impl HttpError {
    pub(super) fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        HttpError {
            kind,
            message: message.into(),
        }
    }

    /// An I/O error as `kind_default`, except timeouts which are always [`ErrorKind::Timeout`].
    fn from_io(kind_default: ErrorKind, context: &str, error: &io::Error) -> Self {
        let kind = match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => ErrorKind::Timeout,
            _ => kind_default,
        };
        HttpError::new(kind, format!("{context}: {error}"))
    }
}
