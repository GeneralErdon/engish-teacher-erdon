//! A loopback port for the api.

use std::io;
use std::net::{Ipv4Addr, TcpListener};

/// A port nothing listens on right now on 127.0.0.1.
///
/// # Errors
///
/// When no port can be bound.
pub fn free_port() -> io::Result<u16> {
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port())
}

#[cfg(test)]
#[path = "tests/port.rs"]
mod tests;
