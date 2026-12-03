//! Whether the api answers `GET /healthz`: a raw HTTP/1.1 request, no HTTP crate.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const OK: &[u8] = b"HTTP/1.1 200";

/// True when the api on `port` answers 200 within `timeout` in all (connecting included).
#[must_use]
pub fn healthy(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Some(left) = remaining(deadline) else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&address, left) else {
        return false;
    };
    let request =
        format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    let sent = stream
        .set_write_timeout(Some(left))
        .and_then(|()| stream.write_all(request.as_bytes()));
    if sent.is_err() {
        return false;
    }
    let mut reply = Vec::with_capacity(OK.len());
    let mut chunk = [0_u8; 64];
    while reply.len() < OK.len() {
        // The whole check is bounded, not each read: a reply trickling in is no answer.
        let Some(left) = remaining(deadline) else {
            return false;
        };
        if stream.set_read_timeout(Some(left)).is_err() {
            return false;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => reply.extend_from_slice(&chunk[..read]),
        }
    }
    reply.starts_with(OK)
}

/// The time left before `deadline`, if any.
fn remaining(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
}

#[cfg(test)]
#[path = "tests/health.rs"]
mod tests;
