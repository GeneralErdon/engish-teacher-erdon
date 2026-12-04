use super::*;
use std::net::TcpListener;

#[test]
fn the_port_can_be_bound_on_loopback() {
    let port = free_port().expect("finds a free port");

    assert_ne!(port, 0);
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("the port is free");
    assert_eq!(listener.local_addr().expect("has an address").port(), port);
}

#[test]
fn every_port_given_can_be_bound() {
    for _ in 0..5 {
        let port = free_port().expect("finds a free port");
        TcpListener::bind(("127.0.0.1", port)).expect("the port is free");
    }
}
