//! The WebSocket clients of the conversation's tests (`ws_api`, `containers_task_routing`,
//! `lifeline_process`):
//! - [`Socket`], a client as the app is one (`tokio-tungstenite`): it answers pings and close
//!   frames by itself, and reads the api's events ([`ServerEvent`]) and the tutor's voice. Every
//!   wait is bounded by [`TIMEOUT`]: a broken api fails the test instead of hanging it.
//! - [`RawSocket`], the bytes on the wire: the handshake as sent and its answer, client frames
//!   built by hand ([`client_frame`]; masked with the key `00 00 00 00`, so a payload goes out
//!   unchanged), and the server's frames as they come, pings included, never answered unless the
//!   test answers them. It reads without waiting ([`RawSocket::try_frame`]) for the tests that
//!   run on a paused clock.

#![allow(dead_code, reason = "each test target uses part of the helpers")]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{SinkExt as _, StreamExt as _};
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use vt_contracts::ws::{ErrorCode, ServerEvent};

/// The longest wait for the api's next frame: long enough never to fire on a working api
/// (Python's `TIMEOUT_S`).
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// The key of every handshake here, and the answer it expects (RFC 6455's own example).
pub const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
pub const ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

/// The close frame's opcode, and the others the tests send or read.
pub const CONTINUATION: u8 = 0x0;
pub const TEXT: u8 = 0x1;
pub const BINARY: u8 = 0x2;
pub const CLOSE: u8 = 0x8;
pub const PING: u8 = 0x9;
pub const PONG: u8 = 0xA;

// ---------------------------------------------------------------- the app's client

/// What came next on a [`Socket`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// A text frame, as sent.
    Text(String),
    /// A binary frame: the tutor's voice.
    Binary(Vec<u8>),
    /// The api's close frame: its code (`None` when it had none) and reason.
    Close(Option<u16>, String),
    /// The connection ended without a close frame (or broke).
    Dropped(String),
}

impl Frame {
    /// The close code, when this is a close frame that has one.
    pub fn close_code(&self) -> Option<u16> {
        match self {
            Self::Close(code, _) => *code,
            _ => None,
        }
    }
}

/// An event or a chunk of the tutor's voice, in the order they came.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Received {
    Event(ServerEvent),
    Audio(Vec<u8>),
}

impl Received {
    /// The event's `type`, or `"audio"`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Event(event) => event.tag(),
            Self::Audio(_) => "audio",
        }
    }
}

/// The handshake was answered with something other than a 101.
#[derive(Debug)]
pub struct Refused {
    pub status: u16,
    pub headers: Box<tungstenite::http::HeaderMap>,
    pub body: Vec<u8>,
}

/// `serde_json::from_str::<ServerEvent>`, Python's `SERVER_EVENT.validate_json`; panics with the
/// frame when it is not a server event.
pub fn parse_event(text: &str) -> ServerEvent {
    serde_json::from_str(text)
        .unwrap_or_else(|error| panic!("not a server event ({error}): {text}"))
}

/// `error:<code>` for an error event, its `type` otherwise (Python's `_kind`).
pub fn kind_of(event: &ServerEvent) -> String {
    match event {
        ServerEvent::ErrorEvent(error) => format!("error:{}", code_name(error.code)),
        other => other.tag().to_owned(),
    }
}

/// The code as the protocol writes it (`bad_event`).
pub fn code_name(code: ErrorCode) -> String {
    match serde_json::to_value(code) {
        Ok(Value::String(name)) => name,
        other => panic!("an error code is written as a string: {other:?}"),
    }
}

/// A client of `/ws/session` as the app is one.
pub struct Socket {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// Every text frame received so far, as sent.
    pub texts: Vec<String>,
}

/// Opens `url` (`ws://host:port/path`) with `headers` added to the handshake (an `Origin`).
///
/// # Errors
/// The handshake was answered with another status (a refused origin: 403).
///
/// # Panics
/// No connection, or a handshake that broke off.
pub async fn connect(url: &str, headers: &[(&str, &str)]) -> Result<Socket, Refused> {
    let mut request = url
        .into_client_request()
        .unwrap_or_else(|error| panic!("{url}: not a WebSocket URL: {error}"));
    for (name, value) in headers {
        request.headers_mut().append(
            HeaderName::from_bytes(name.as_bytes()).expect("a header name"),
            HeaderValue::from_str(value).expect("a header value"),
        );
    }
    let Ok(answer) = tokio::time::timeout(TIMEOUT, tokio_tungstenite::connect_async(request)).await
    else {
        panic!("{url}: no handshake answer in {TIMEOUT:?}");
    };
    match answer {
        Ok((stream, _)) => Ok(Socket {
            stream,
            texts: Vec::new(),
        }),
        Err(tungstenite::Error::Http(response)) => {
            let (parts, body) = response.into_parts();
            Err(Refused {
                status: parts.status.as_u16(),
                headers: Box::new(parts.headers),
                body: body.unwrap_or_default(),
            })
        }
        Err(error) => panic!("{url}: the handshake failed: {error}"),
    }
}

/// [`connect`], which must be accepted.
pub async fn open(url: &str, headers: &[(&str, &str)]) -> Socket {
    connect(url, headers).await.unwrap_or_else(|refused| {
        panic!(
            "{url}: the handshake was refused with {}: {}",
            refused.status,
            String::from_utf8_lossy(&refused.body)
        )
    })
}

impl Socket {
    pub async fn send_text(&mut self, text: &str) {
        self.send(Message::text(text)).await;
    }

    /// One event, written as Python's `json.dumps(...)`.
    pub async fn send_json(&mut self, event: &Value) {
        self.send_text(&event.to_string()).await;
    }

    pub async fn send_binary(&mut self, bytes: &[u8]) {
        self.send(Message::binary(bytes.to_vec())).await;
    }

    async fn send(&mut self, message: Message) {
        tokio::time::timeout(TIMEOUT, self.stream.send(message))
            .await
            .unwrap_or_else(|_| panic!("a frame not sent in {TIMEOUT:?}"))
            .unwrap_or_else(|error| panic!("a frame not sent: {error}"));
    }

    /// The next frame (pings and pongs are answered and skipped), if one comes within `within`.
    pub async fn try_next(&mut self, within: Duration) -> Option<Frame> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let next = tokio::time::timeout_at(deadline, self.stream.next())
                .await
                .ok()?;
            let frame = match next {
                None => Frame::Dropped("the stream ended".to_owned()),
                Some(Err(error)) => Frame::Dropped(error.to_string()),
                Some(Ok(Message::Text(text))) => {
                    self.texts.push(text.to_string());
                    Frame::Text(text.to_string())
                }
                Some(Ok(Message::Binary(bytes))) => Frame::Binary(bytes.to_vec()),
                Some(Ok(Message::Close(close))) => match close {
                    Some(close) => {
                        Frame::Close(Some(u16::from(close.code)), close.reason.to_string())
                    }
                    None => Frame::Close(None, String::new()),
                },
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
            };
            return Some(frame);
        }
    }

    /// The next frame; panics if none comes within [`TIMEOUT`].
    pub async fn next(&mut self) -> Frame {
        match self.try_next(TIMEOUT).await {
            Some(frame) => frame,
            None => panic!("no frame in {TIMEOUT:?}; the api sent {:?}", self.kinds()),
        }
    }

    /// The next frame, which must be an event (Python's `receive_text`, then `validate_json`).
    pub async fn event(&mut self) -> ServerEvent {
        match self.next().await {
            Frame::Text(text) => parse_event(&text),
            other => panic!(
                "an event expected, {other:?} came; the api sent {:?}",
                self.kinds()
            ),
        }
    }

    /// The next `count` events (Python's `_receive`).
    pub async fn events(&mut self, count: usize) -> Vec<ServerEvent> {
        let mut events = Vec::with_capacity(count);
        for _ in 0..count {
            events.push(self.event().await);
        }
        events
    }

    /// Events and audio frames, up to and including the first event of type `kind` (Python's
    /// `_receive_until`).
    pub async fn until(&mut self, kind: &str) -> Vec<Received> {
        let mut received = Vec::new();
        loop {
            match self.next().await {
                Frame::Binary(pcm) => received.push(Received::Audio(pcm)),
                Frame::Text(text) => {
                    let event = parse_event(&text);
                    let done = event.tag() == kind;
                    received.push(Received::Event(event));
                    if done {
                        return received;
                    }
                }
                other => panic!(
                    "no {kind} before {other:?}; the api sent {:?}",
                    self.kinds()
                ),
            }
        }
    }

    /// Sends a typed turn; the raw text frames up to its `turn.metrics`, or up to `llm_failed`
    /// when the reply fails (Python's `_text_turn`).
    pub async fn text_turn(&mut self, text: &str) -> Vec<String> {
        self.send_json(&serde_json::json!({"type": "input.text", "v": 1, "text": text}))
            .await;
        let mut frames = Vec::new();
        loop {
            match self.next().await {
                Frame::Text(frame) => {
                    let event = parse_event(&frame);
                    frames.push(frame);
                    let failed = matches!(
                        &event,
                        ServerEvent::ErrorEvent(error) if error.code == ErrorCode::LlmFailed
                    );
                    if matches!(event, ServerEvent::TurnMetrics(_)) || failed {
                        return frames;
                    }
                }
                Frame::Binary(_) => {}
                other => panic!(
                    "the turn {text:?} ended with {other:?}; the api sent {:?}",
                    self.kinds()
                ),
            }
        }
    }

    /// `session.start`, then its `session.ready` (and nothing else read).
    pub async fn start(&mut self) -> ServerEvent {
        self.send_json(&serde_json::json!({"type": "session.start", "v": 1}))
            .await;
        self.event().await
    }

    /// `session.end`, then whatever still comes (a reply it interrupted, a correction) until the
    /// socket ends, as Python sent it and left: the frame that ended the socket.
    pub async fn end(&mut self) -> Frame {
        self.send_json(&serde_json::json!({"type": "session.end", "v": 1}))
            .await;
        loop {
            match self.next().await {
                Frame::Text(_) | Frame::Binary(_) => {}
                other => return other,
            }
        }
    }

    /// Python's `_end`, once a turn is over: `session.end`, then the api's close, with only the
    /// corrections still on their way before it (a closing conversation waits for them).
    pub async fn end_cleanly(&mut self) -> Frame {
        self.send_json(&serde_json::json!({"type": "session.end", "v": 1}))
            .await;
        self.closing().await
    }

    /// Reads until the socket ends, allowing only corrections before: the frame that ended it.
    pub async fn closing(&mut self) -> Frame {
        loop {
            match self.next().await {
                Frame::Text(text) if matches!(parse_event(&text), ServerEvent::Correction(_)) => {}
                other @ (Frame::Close(..) | Frame::Dropped(_)) => return other,
                other => panic!(
                    "a close expected, {other:?} came; the api sent {:?}",
                    self.kinds()
                ),
            }
        }
    }

    /// The client goes away: a close frame (1000, as Starlette's test client sent on leaving),
    /// then the connection is dropped once the api answers (or after [`TIMEOUT`]).
    pub async fn leave(mut self) {
        let _ = tokio::time::timeout(TIMEOUT, self.stream.close(None)).await;
        let _ = self.try_next(Duration::from_secs(1)).await;
    }

    /// Every event received so far, parsed.
    pub fn received_events(&self) -> Vec<ServerEvent> {
        self.texts.iter().map(|text| parse_event(text)).collect()
    }

    /// Python's `Conversation.kinds`: [`kind_of`] each event received so far.
    pub fn kinds(&self) -> Vec<String> {
        self.texts
            .iter()
            .map(|text| {
                serde_json::from_str::<ServerEvent>(text).map_or_else(
                    |_| format!("<not an event: {text}>"),
                    |event| kind_of(&event),
                )
            })
            .collect()
    }
}

// ---------------------------------------------------------------- bytes on the wire

/// A server frame as it came.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFrame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
}

impl RawFrame {
    /// A close frame's code and reason (`None` for any other frame, or a close without a code).
    pub fn close(&self) -> Option<(u16, String)> {
        if self.opcode != CLOSE || self.payload.len() < 2 {
            return None;
        }
        let code = u16::from_be_bytes([self.payload[0], self.payload[1]]);
        Some((
            code,
            String::from_utf8_lossy(&self.payload[2..]).into_owned(),
        ))
    }
}

/// What a read without waiting found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Polled {
    Frame(RawFrame),
    /// Nothing complete yet.
    Nothing,
    /// The server closed the connection (or reset it), nothing left to read.
    Ended,
}

/// An answer to a handshake: its status, headers (names in lower case) and, when it is not a
/// 101, its body.
#[derive(Debug, Clone)]
pub struct Head {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Head {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The headers but `date`, as the golden keeps them.
    pub fn headers_but_date(&self) -> Vec<(String, String)> {
        let mut kept: Vec<_> = self
            .headers
            .iter()
            .filter(|(name, _)| name != "date")
            .cloned()
            .collect();
        kept.sort();
        kept
    }
}

/// A client frame: `opcode`, `fin`, the length, the mask key `00 00 00 00`, then `payload`
/// unchanged.
pub fn client_frame(opcode: u8, fin: bool, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![if fin { 0x80 } else { 0 } | opcode];
    match payload.len() {
        size if size < 126 => frame.push(0x80 | u8::try_from(size).expect("under 126")),
        size if size < 65_536 => {
            frame.push(0x80 | 0x7E);
            frame.extend_from_slice(&u16::try_from(size).expect("under 65 536").to_be_bytes());
        }
        size => {
            frame.push(0x80 | 0x7F);
            frame.extend_from_slice(&u64::try_from(size).expect("a length").to_be_bytes());
        }
    }
    frame.extend_from_slice(&[0, 0, 0, 0]);
    frame.extend_from_slice(payload);
    frame
}

/// The handshake request for `path`, with `Host: host` and `headers`, as bytes.
pub fn upgrade_request(path: &str, host: &str, headers: &[(&str, &str)]) -> Vec<u8> {
    let mut lines = vec![
        format!("GET {path} HTTP/1.1"),
        format!("Host: {host}"),
        "Upgrade: websocket".to_owned(),
        "Connection: Upgrade".to_owned(),
        format!("Sec-WebSocket-Key: {KEY}"),
        "Sec-WebSocket-Version: 13".to_owned(),
    ];
    lines.extend(
        headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}")),
    );
    (lines.join("\r\n") + "\r\n\r\n").into_bytes()
}

/// A connection that speaks frames by hand.
pub struct RawSocket {
    reader: OwnedReadHalf,
    writer: Arc<tokio::sync::Mutex<OwnedWriteHalf>>,
    buffer: Vec<u8>,
    /// The client's own address: what the access lines name.
    pub client: SocketAddr,
}

impl RawSocket {
    /// Sends `request` (a handshake, or any request) on a new connection and reads the answer's
    /// head; an answer that is not a 101 is read to its end.
    pub async fn exchange(address: SocketAddr, request: &[u8]) -> (Self, Head) {
        let stream = tokio::time::timeout(TIMEOUT, TcpStream::connect(address))
            .await
            .expect("a connection in time")
            .expect("a connection");
        let client = stream.local_addr().expect("the client's address");
        let (reader, mut writer) = stream.into_split();
        writer
            .write_all(request)
            .await
            .expect("the request is sent");
        let mut socket = Self {
            reader,
            writer: Arc::new(tokio::sync::Mutex::new(writer)),
            buffer: Vec::new(),
            client,
        };
        let head = tokio::time::timeout(TIMEOUT, socket.read_head())
            .await
            .unwrap_or_else(|_| panic!("no answer to the handshake in {TIMEOUT:?}"));
        (socket, head)
    }

    /// The handshake of `path` on `address` (`Host` naming that address), with `headers`.
    pub async fn handshake(
        address: SocketAddr,
        path: &str,
        headers: &[(&str, &str)],
    ) -> (Self, Head) {
        Self::exchange(
            address,
            &upgrade_request(path, &address.to_string(), headers),
        )
        .await
    }

    /// [`RawSocket::handshake`], which must be accepted.
    pub async fn open(address: SocketAddr, path: &str) -> Self {
        let (socket, head) = Self::handshake(address, path, &[]).await;
        assert_eq!(
            head.status,
            101,
            "{path}: not accepted: {head:?} {}",
            String::from_utf8_lossy(&head.body)
        );
        socket
    }

    async fn read_head(&mut self) -> Head {
        while !self.buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            let mut chunk = [0_u8; 4096];
            let read = self.reader.read(&mut chunk).await.unwrap_or(0);
            assert!(
                read > 0,
                "the connection closed before an answer: {:?}",
                self.buffer
            );
            self.buffer.extend_from_slice(&chunk[..read]);
        }
        let end = self
            .buffer
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("the head's end");
        let head = String::from_utf8_lossy(&self.buffer[..end]).into_owned();
        self.buffer.drain(..end + 4);
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or_default();
        let status = status_line
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or_else(|| panic!("not a status line: {status_line:?}"));
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        let mut body = Vec::new();
        if status != 101 {
            let length = headers
                .iter()
                .find(|(name, _)| name == "content-length")
                .and_then(|(_, value)| value.parse::<usize>().ok());
            body = std::mem::take(&mut self.buffer);
            loop {
                if length.is_some_and(|length| body.len() >= length) {
                    break;
                }
                let mut chunk = [0_u8; 4096];
                match self.reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => body.extend_from_slice(&chunk[..read]),
                }
            }
        }
        Head {
            status,
            headers,
            body,
        }
    }

    /// Writes `bytes`; an error (the server closed first) is ignored.
    pub async fn send_bytes(&self, bytes: &[u8]) {
        let _ = self.writer.lock().await.write_all(bytes).await;
    }

    /// Writes one client frame; an error (the server closed first) is ignored.
    pub async fn send(&self, opcode: u8, fin: bool, payload: &[u8]) {
        self.send_bytes(&client_frame(opcode, fin, payload)).await;
    }

    /// Writes `bytes` on a task of its own, while the test reads: the server may stop reading
    /// (and close) before they are all out. Errors are ignored.
    pub fn send_in_background(&self, bytes: Vec<u8>) -> tokio::task::JoinHandle<()> {
        let writer = Arc::clone(&self.writer);
        tokio::spawn(async move {
            let _ = writer.lock().await.write_all(&bytes).await;
        })
    }

    /// Writes `frame` `count` times on a task of its own, counting in `sent` each one the
    /// connection took; it stops at the first error.
    pub fn repeat_in_background(
        &self,
        frame: Vec<u8>,
        count: usize,
        sent: Arc<std::sync::atomic::AtomicUsize>,
    ) -> tokio::task::JoinHandle<()> {
        let writer = Arc::clone(&self.writer);
        tokio::spawn(async move {
            let mut writer = writer.lock().await;
            for _ in 0..count {
                if writer.write_all(&frame).await.is_err() {
                    return;
                }
                sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        })
    }

    /// A whole frame from the buffer, if it holds one.
    fn parsed(&mut self) -> Option<RawFrame> {
        let buffer = &self.buffer;
        if buffer.len() < 2 {
            return None;
        }
        let (length, offset) = match buffer[1] & 0x7F {
            126 if buffer.len() >= 4 => {
                (usize::from(u16::from_be_bytes([buffer[2], buffer[3]])), 4)
            }
            127 if buffer.len() >= 10 => {
                let mut bytes = [0_u8; 8];
                bytes.copy_from_slice(&buffer[2..10]);
                (
                    usize::try_from(u64::from_be_bytes(bytes)).expect("a length"),
                    10,
                )
            }
            126 | 127 => return None,
            length => (usize::from(length), 2),
        };
        assert_eq!(buffer[1] & 0x80, 0, "a server frame is never masked");
        if buffer.len() < offset + length {
            return None;
        }
        let frame = RawFrame {
            fin: buffer[0] & 0x80 != 0,
            opcode: buffer[0] & 0x0F,
            payload: buffer[offset..offset + length].to_vec(),
        };
        self.buffer.drain(..offset + length);
        Some(frame)
    }

    /// The next frame; `None` once the server has closed the connection. Panics if nothing
    /// comes within `within`.
    pub async fn frame(&mut self, within: Duration) -> Option<RawFrame> {
        let read = async {
            loop {
                if let Some(frame) = self.parsed() {
                    return Some(frame);
                }
                let mut chunk = vec![0_u8; 65_536];
                match self.reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => return None,
                    Ok(read) => self.buffer.extend_from_slice(&chunk[..read]),
                }
            }
        };
        tokio::time::timeout(within, read)
            .await
            .unwrap_or_else(|_| panic!("no frame and no end in {within:?}"))
    }

    /// Frames until the server closes the connection.
    pub async fn frames_to_the_end(&mut self, within: Duration) -> Vec<RawFrame> {
        let mut frames = Vec::new();
        while let Some(frame) = self.frame(within).await {
            frames.push(frame);
        }
        frames
    }

    /// Reads what has arrived, without waiting (for a paused clock).
    pub fn try_frame(&mut self) -> Polled {
        loop {
            if let Some(frame) = self.parsed() {
                return Polled::Frame(frame);
            }
            let mut chunk = vec![0_u8; 65_536];
            match self.reader.try_read(&mut chunk) {
                Ok(0) => return Polled::Ended,
                Ok(read) => self.buffer.extend_from_slice(&chunk[..read]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    return Polled::Nothing;
                }
                Err(_) => return Polled::Ended,
            }
        }
    }

    /// On a paused clock: lets every other task run (the runtime polls the sockets on each
    /// yield) until a frame or the end arrives, without moving the clock. Panics after 10 s of
    /// real time.
    pub async fn arrived(&mut self) -> Polled {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match self.try_frame() {
                Polled::Nothing if Instant::now() < deadline => tokio::task::yield_now().await,
                Polled::Nothing => panic!("nothing arrived in {TIMEOUT:?} of real time"),
                other => return other,
            }
        }
    }

    /// On a paused clock: lets every other task run for a while, then reads without waiting.
    pub async fn after_settling(&mut self) -> Polled {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
        self.try_frame()
    }
}
