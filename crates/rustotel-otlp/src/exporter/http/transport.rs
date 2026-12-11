// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! One POST over a reused or fresh connection: `RequestsHTTPTransport.request`.

use super::connection::{connect, Conn};
use super::response::{read_response, Response};
use super::{ErrorKind, HttpError, Post};
use crate::endpoint::Endpoint;
use crate::exporter::deadline_after;
use std::time::Duration;

/// Keep-alive HTTP/1.1 POST client for one endpoint.
pub(in crate::exporter) struct Transport {
    endpoint: Endpoint,
    /// Header block written after the request line (without `Content-Length`).
    header_block: Vec<u8>,
    /// The idle connection of the previous request, if it may be reused.
    conn: Option<Conn>,
    /// Request bytes of the call in progress, kept to reuse its allocation.
    request: Vec<u8>,
}

impl Transport {
    pub(in crate::exporter) fn new(endpoint: Endpoint, header_block: Vec<u8>) -> Self {
        Transport {
            endpoint,
            header_block,
            conn: None,
            request: Vec::new(),
        }
    }

    fn post_once(&mut self, body: &[u8], timeout: Duration) -> Result<Response, HttpError> {
        let deadline = deadline_after(timeout);
        let idle = self.conn.take().and_then(|mut c| c.is_alive().then_some(c));
        let mut conn = match idle {
            Some(conn) => conn,
            None => Conn::new(connect(&self.endpoint.host, self.endpoint.port, deadline)?),
        };
        self.build_request(body);
        conn.write_all(&self.request, deadline)
            .map_err(|e| HttpError::from_io(ErrorKind::Connection, "sending the request", &e))?;
        let (response, reusable) = read_response(&mut conn, deadline)?;
        if reusable {
            self.conn = Some(conn);
        }
        Ok(response)
    }

    fn build_request(&mut self, body: &[u8]) {
        let request = &mut self.request;
        request.clear();
        request.extend_from_slice(b"POST ");
        request.extend_from_slice(self.endpoint.target.as_bytes());
        request.extend_from_slice(b" HTTP/1.1\r\n");
        request.extend_from_slice(&self.header_block);
        request.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        request.extend_from_slice(body);
    }
}

impl Post for Transport {
    /// One attempt, the whole of it (connect, write and read together) within `timeout`. A zero
    /// timeout is refused before anything is sent, as `requests` does.
    fn post(&mut self, body: &[u8], timeout: Duration) -> Result<Response, HttpError> {
        if timeout.is_zero() {
            return Err(HttpError::new(
                ErrorKind::Other,
                "Attempted to set connect timeout to 0.0, but the timeout cannot be set to a value less than or equal to 0.",
            ));
        }
        self.post_once(body, timeout)
    }

    fn disconnect(&mut self) {
        self.conn = None;
    }
}
