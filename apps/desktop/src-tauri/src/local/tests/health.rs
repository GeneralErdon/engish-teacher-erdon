use super::*;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Long enough never to fire on a slow CI runner when the server does answer.
const GENEROUS: Duration = Duration::from_secs(5);
/// For the cases that must give up: short, so the tests stay fast.
const SHORT: Duration = Duration::from_millis(500);
/// How much later than its timeout `healthy` may give up.
const SLACK: Duration = Duration::from_secs(1);

const OK: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 15\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{\"status\":\"ok\"}";

fn expected_request(port: u16) -> String {
    format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
}

/// A one-shot server on a free loopback port. It waits `delay`, reads one request, sends each
/// chunk of the reply (50 ms apart, so the client sees them in separate reads), then closes.
/// The handle gives back the request, or `None` when no client came within a few seconds.
fn serve(delay: Duration, reply: &'static [&'static [u8]]) -> (u16, JoinHandle<Option<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds a free port");
    let port = listener.local_addr().expect("has an address").port();
    let server = thread::spawn(move || {
        let mut stream = accept_within(&listener, GENEROUS)?;
        thread::sleep(delay);
        stream
            .set_read_timeout(Some(GENEROUS))
            .expect("sets a timeout");
        stream.set_nodelay(true).expect("sends at once");
        let request = read_request(&mut stream);
        for (i, chunk) in reply.iter().enumerate() {
            if i > 0 {
                thread::sleep(Duration::from_millis(50));
            }
            if stream
                .write_all(chunk)
                .and_then(|()| stream.flush())
                .is_err()
            {
                break;
            }
        }
        Some(request)
    });
    (port, server)
}

/// Accepts one client, or gives up after `wait` so a test that never connects cannot hang.
fn accept_within(listener: &TcpListener, wait: Duration) -> Option<TcpStream> {
    listener.set_nonblocking(true).expect("can poll");
    let deadline = Instant::now() + wait;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                // Windows hands the listener's non-blocking mode down to the accepted socket.
                stream.set_nonblocking(false).expect("can block");
                return Some(stream);
            }
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return None,
        }
    }
}

/// Reads up to the blank line that ends the request's head.
fn read_request(stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    while !request.ends_with(b"\r\n\r\n") {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

fn request_seen(server: JoinHandle<Option<String>>) -> String {
    server
        .join()
        .expect("the server thread ends")
        .expect("healthy connected")
}

/// A port nothing listens on: bound, then released.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds a free port");
    listener.local_addr().expect("has an address").port()
}

#[test]
fn a_200_is_healthy() {
    let (port, server) = serve(Duration::ZERO, &[OK]);

    assert!(healthy(port, GENEROUS));
    request_seen(server);
}

#[test]
fn the_request_is_a_get_of_healthz_with_a_loopback_host() {
    let (port, server) = serve(Duration::ZERO, &[OK]);

    assert!(healthy(port, GENEROUS));

    assert_eq!(request_seen(server), expected_request(port));
}

#[test]
fn a_reply_that_arrives_in_pieces_is_read_whole() {
    let (port, server) = serve(
        Duration::ZERO,
        &[b"HTTP/1.", b"1 20", b"0 OK\r\ncontent-length: 0\r\n\r\n"],
    );

    assert!(healthy(port, GENEROUS));
    request_seen(server);
}

#[test]
fn a_slow_answer_within_the_timeout_is_healthy() {
    let (port, server) = serve(Duration::from_millis(300), &[OK]);

    assert!(healthy(port, GENEROUS));
    request_seen(server);
}

#[test]
fn a_503_is_not_healthy() {
    let (port, server) = serve(
        Duration::ZERO,
        &[b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"],
    );

    assert!(!healthy(port, GENEROUS));
    request_seen(server);
}

#[test]
fn another_kind_of_server_is_not_healthy() {
    let (port, server) = serve(Duration::ZERO, &[b"SSH-2.0-OpenSSH_9.9\r\n"]);

    assert!(!healthy(port, GENEROUS));
    request_seen(server);
}

#[test]
fn a_server_that_closes_without_a_word_is_not_healthy() {
    let (port, server) = serve(Duration::ZERO, &[]);

    assert!(!healthy(port, GENEROUS));
    request_seen(server);
}

#[test]
fn no_listener_is_not_healthy_within_the_timeout() {
    let port = closed_port();
    let started = Instant::now();

    assert!(!healthy(port, SHORT));
    let elapsed = started.elapsed();
    assert!(elapsed < SHORT + SLACK, "gave up after {elapsed:?}");
}

#[test]
fn a_listener_that_never_answers_is_not_healthy_after_about_the_timeout() {
    // Never accepted: the OS completes the connection, the request is buffered, no reply comes.
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds a free port");
    let port = listener.local_addr().expect("has an address").port();
    // Closed in the end, so a check that waits forever fails here instead of hanging the run.
    thread::spawn(move || {
        thread::sleep(SHORT + 3 * SLACK);
        drop(listener);
    });
    let started = Instant::now();

    assert!(!healthy(port, SHORT));
    let elapsed = started.elapsed();
    assert!(elapsed < SHORT + SLACK, "gave up after {elapsed:?}");
}

#[test]
fn a_zero_timeout_is_never_healthy() {
    // A listener is there; there is just no time to ask it.
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds a free port");
    let port = listener.local_addr().expect("has an address").port();

    assert!(!healthy(port, Duration::ZERO));
    drop(listener);
}

/// `timeout` bounds the whole check, as health.rs promises ("answers 200 within `timeout`"),
/// not each read: a 200 arriving a byte every 50 ms takes 550 ms, longer than a 200 ms timeout.
/// Per read, a slow server could hold each 250 ms poll for 12 × the timeout.
#[test]
fn a_200_trickling_in_past_the_timeout_is_not_healthy() {
    let timeout = Duration::from_millis(200);
    let (port, _server) = serve(
        Duration::ZERO,
        &[
            b"H",
            b"T",
            b"T",
            b"P",
            b"/",
            b"1",
            b".",
            b"1",
            b" ",
            b"2",
            b"0",
            b"0 OK\r\ncontent-length: 0\r\n\r\n",
        ],
    );
    let started = Instant::now();

    assert!(!healthy(port, timeout));
    let elapsed = started.elapsed();
    assert!(elapsed < timeout + SLACK, "gave up after {elapsed:?}");
}
