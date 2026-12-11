//! Blocking socket helpers shared by the exporters: every call is bounded by an absolute
//! deadline instead of a per-call timeout, so a slow peer cannot stretch an export.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Time left until `deadline`; a timeout error once it has passed. `set_*_timeout` rejects a
/// zero duration, so callers must never see one.
pub(crate) fn time_left(deadline: Instant) -> io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(io::Error::new(io::ErrorKind::TimedOut, "deadline exceeded"))
    } else {
        Ok(left)
    }
}

/// Opens a TCP connection to the first resolved address that accepts one in time. The whole
/// attempt (all addresses) is bounded by `deadline`.
pub(crate) fn connect(host: &str, port: u16, deadline: Instant) -> io::Result<TcpStream> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| io::Error::new(e.kind(), format!("could not resolve {host}: {e}")))?
        .collect();
    let mut last_error = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, time_left(deadline)?) {
            Ok(stream) => return Ok(stream),
            Err(e) => {
                last_error = Some(io::Error::new(
                    e.kind(),
                    format!("connection to {addr} failed: {e}"),
                ))
            }
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, format!("no address for {host}"))
    }))
}

/// Writes all of `data`, each `write` bounded by what is left of `deadline`.
pub(crate) fn write_all(
    stream: &mut TcpStream,
    mut data: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    while !data.is_empty() {
        stream.set_write_timeout(Some(time_left(deadline)?))?;
        match stream.write(data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// One `read` into `buf`, waiting at most until `deadline`. `Ok(0)` is end of stream.
pub(crate) fn read_some(
    stream: &mut TcpStream,
    buf: &mut [u8],
    deadline: Instant,
) -> io::Result<usize> {
    loop {
        stream.set_read_timeout(Some(time_left(deadline)?))?;
        match stream.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            other => return other,
        }
    }
}
