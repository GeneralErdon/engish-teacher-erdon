//! `/ws/session`: the realtime conversation (protocol: `vt_contracts::ws`), as the Python api
//! served it under uvicorn.
//!
//! Text frames carry JSON events; binary frames carry audio: the microphone from the client
//! (PCM16, mono, 16 kHz), the tutor's voice from the server (PCM16, mono, 24 kHz).
//!
//! The socket keeps uvicorn's defaults: messages up to 16 MiB (a larger one closes with 1009),
//! a ping every 20 s answered within 20 s (or 1011), invalid UTF-8 in a text frame closes with
//! 1007, and no compression is negotiated. A reader task takes the frames off the socket, so
//! pings, pongs and closes are handled while the session works on an event.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::FromRequestParts;
use axum::extract::Request;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::stream::{SplitSink, SplitStream};
use futures::{FutureExt as _, SinkExt as _, StreamExt as _};
use http::header::{
    ALLOW, CONNECTION, CONTENT_TYPE, HOST, ORIGIN, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_VERSION,
    UPGRADE,
};
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use tokio::sync::{Notify, mpsc};
use tokio::task::AbortHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use vt_contracts::ws::{ErrorCode, ErrorEvent, PROTOCOL_VERSION, ServerEvent, parse_client_event};

use crate::container::Container;
use crate::ports::notebook::SessionNotebook;
use crate::realtime::session::{
    Closed, ConversationSession, SendAudio, SendEvent, SessionDeps, SessionError,
};

/// The conversation's path.
pub const PATH: &str = "/ws/session";
/// uvicorn's `ws_max_size`.
const MAX_MESSAGE: usize = 16 << 20;
/// uvicorn's `ws_ping_interval` and `ws_ping_timeout`.
const PING_INTERVAL: Duration = Duration::from_secs(20);
const PING_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a close the server began waits for the client's answer.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the reader's last write (its close frame) may wait for a stalled socket.
const FINAL_WRITE: Duration = Duration::from_secs(1);

const NORMAL_CLOSURE: u16 = 1000;
const PROTOCOL_ERROR: u16 = 1002;
const INVALID_DATA: u16 = 1007;
const MESSAGE_TOO_BIG: u16 = 1009;
const INTERNAL_ERROR: u16 = 1011;
const SERVICE_RESTART: u16 = 1012;

/// A WebSocket handshake, as uvicorn told one: an `Upgrade: websocket` header, with `upgrade`
/// among the `Connection` header's tokens.
#[must_use]
pub fn is_upgrade(headers: &HeaderMap) -> bool {
    let upgrade = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
    upgrade
        && headers
            .get(UPGRADE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("websocket"))
}

/// uvicorn's answer to a WebSocket closed before it was accepted: a bare 403, the connection
/// closed after it.
#[must_use]
pub fn refused() -> Response {
    let mut response = StatusCode::FORBIDDEN.into_response();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(CONNECTION, HeaderValue::from_static("close"));
    response
}

/// Browsers apply no CORS to web sockets, so any page could open this socket and spend the
/// learner's API credits. Allowed: clients that send no `Origin` (not a browser), the app's own
/// origins, and the page the api serves itself (the origin's raw netloc is the `Host`).
#[must_use]
pub fn origin_allowed(origin: Option<&str>, allowed: &[String], host: Option<&str>) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    if allowed.iter().any(|allowed| allowed == origin) {
        return true;
    }
    netloc(origin).is_some_and(|netloc| Some(netloc.as_str()) == host)
}

/// `urllib.parse.urlsplit(url).netloc` as Python 3.14 reads it; `None` where it raised (a
/// bracket of an IPv6 address unmatched).
fn netloc(url: &str) -> Option<String> {
    let url: String = url
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let mut rest = url.as_str();
    if let Some(colon) = rest.find(':')
        && colon > 0
        && rest.as_bytes()[0].is_ascii_alphabetic()
        && rest[..colon]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
    {
        rest = &rest[colon + 1..];
    }
    let Some(after) = rest.strip_prefix("//") else {
        return Some(String::new());
    };
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let netloc = &after[..end];
    if netloc.contains('[') != netloc.contains(']') {
        return None;
    }
    Some(netloc.to_owned())
}

/// A header's value as uvicorn read it: its bytes as latin-1.
fn latin1(value: &HeaderValue) -> String {
    value.as_bytes().iter().copied().map(char::from).collect()
}

/// Marks an answer websockets gave before the app saw the request: uvicorn logged no access
/// line for it.
#[derive(Debug, Clone, Copy)]
pub struct Unlogged;

/// websockets' answer to a handshake it refused before the app ran: an unsupported method (405),
/// or a missing or invalid `Sec-WebSocket-Key` or `Sec-WebSocket-Version` (400). `None` for a
/// handshake it took.
#[must_use]
pub fn handshake_refused(method: &Method, headers: &HeaderMap) -> Option<Response> {
    let refuse = |status: StatusCode, problem: String| {
        let body = format!("Failed to open a WebSocket connection: {problem}.\n");
        let mut response = (status, body).into_response();
        let headers = response.headers_mut();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
        response.extensions_mut().insert(Unlogged);
        response
    };
    if method != Method::GET {
        let mut response = refuse(
            StatusCode::METHOD_NOT_ALLOWED,
            format!("unsupported HTTP method: {method}"),
        );
        response
            .headers_mut()
            .insert(ALLOW, HeaderValue::from_static("GET"));
        return Some(response);
    }
    let Some(key) = headers.get(SEC_WEBSOCKET_KEY).map(latin1) else {
        return Some(refuse(
            StatusCode::BAD_REQUEST,
            "missing Sec-WebSocket-Key header".to_owned(),
        ));
    };
    match base64_length(&key) {
        Ok(16) => {}
        Ok(_) => {
            return Some(refuse(
                StatusCode::BAD_REQUEST,
                format!("invalid Sec-WebSocket-Key header: {key}"),
            ));
        }
        Err(cause) => {
            return Some(refuse(
                StatusCode::BAD_REQUEST,
                format!("invalid Sec-WebSocket-Key header: {key}; {cause}"),
            ));
        }
    }
    match headers.get(SEC_WEBSOCKET_VERSION).map(latin1) {
        None => Some(refuse(
            StatusCode::BAD_REQUEST,
            "missing Sec-WebSocket-Version header".to_owned(),
        )),
        Some(version) if version != "13" => Some(refuse(
            StatusCode::BAD_REQUEST,
            format!("invalid Sec-WebSocket-Version header: {version}"),
        )),
        Some(_) => None,
    }
}

/// The decoded length of `text`, as `base64.b64decode(text, validate=True)` read it, or
/// binascii's complaint.
fn base64_length(text: &str) -> Result<usize, String> {
    let alphabet = |c: char| c.is_ascii_alphanumeric() || c == '+' || c == '/';
    let data = text.trim_end_matches('=');
    if !data.chars().all(alphabet) {
        return Err("Non-base64 digit found".to_owned());
    }
    let count = data.chars().count();
    if count % 4 == 1 {
        return Err(format!(
            "Invalid base64-encoded string: number of data characters ({count}) cannot be 1 \
             more than a multiple of 4"
        ));
    }
    if !text.len().is_multiple_of(4) {
        return Err("Incorrect padding".to_owned());
    }
    Ok(count * 3 / 4)
}

/// The open conversations, so a shutdown can close them (1012) and wait for them.
#[derive(Default)]
pub struct Conversations {
    open: Mutex<HashMap<u64, Open>>,
    next: AtomicU64,
    shutting_down: AtomicBool,
    changed: Notify,
}

struct Open {
    /// Asks the socket to close with 1012 (Service Restart).
    restart: CancellationToken,
    /// The conversation's task, aborted when the shutdown's time is up: its close's guard still
    /// saves its note.
    task: AbortHandle,
}

impl Conversations {
    fn locked(&self) -> MutexGuard<'_, HashMap<u64, Open>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn register(&self, restart: CancellationToken, task: AbortHandle) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let mut open = self.locked();
        if self.shutting_down.load(Ordering::SeqCst) {
            restart.cancel();
        }
        open.insert(id, Open { restart, task });
        id
    }

    fn ended(&self, id: u64) {
        self.locked().remove(&id);
        self.changed.notify_waiters();
    }

    /// Whether a conversation is open.
    pub(crate) fn any_open(&self) -> bool {
        !self.locked().is_empty()
    }

    /// Close every open conversation's socket with 1012, as uvicorn's shutdown did; each then
    /// closes its session.
    pub fn restart_all(&self) {
        let open = self.locked();
        self.shutting_down.store(true, Ordering::SeqCst);
        for conversation in open.values() {
            conversation.restart.cancel();
        }
    }

    /// Returns once every conversation has ended.
    pub async fn closed(&self) {
        loop {
            let changed = self.changed.notified();
            if self.locked().is_empty() {
                return;
            }
            changed.await;
        }
    }

    /// Drop the conversations still closing: their close's guard saves each note.
    pub fn abort_all(&self) {
        for conversation in self.locked().values() {
            conversation.task.abort();
        }
    }
}

/// The handshake: the path, then the origin, then the upgrade.
pub(crate) async fn upgrade(
    container: Arc<Container>,
    cors_origins: &[String],
    conversations: Arc<Conversations>,
    path: &str,
    request: Request,
) -> Response {
    if path != PATH {
        return refused();
    }
    let headers = request.headers();
    let origin = headers.get(ORIGIN).map(latin1);
    let host = headers.get(HOST).map(latin1);
    if !origin_allowed(origin.as_deref(), cors_origins, host.as_deref()) {
        return refused();
    }
    let (mut parts, _body) = request.into_parts();
    let upgrade = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(upgrade) => upgrade,
        Err(rejection) => return rejection.into_response(),
    };
    upgrade
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| connection(socket, container, conversations))
}

/// One conversation, on a task of its own so a shutdown can drop it.
async fn connection(
    socket: WebSocket,
    container: Arc<Container>,
    conversations: Arc<Conversations>,
) {
    let restart = CancellationToken::new();
    let task = tokio::spawn(converse(socket, container, restart.clone()));
    let id = conversations.register(restart, task.abort_handle());
    let _ = task.await;
    conversations.ended(id);
}

type Sink = Arc<tokio::sync::Mutex<Option<SplitSink<WebSocket, Message>>>>;

/// A data frame from the client.
enum Frame {
    Text(Utf8Bytes),
    Binary(Bytes),
}

/// How the session's loop ended.
enum Outcome {
    /// The socket is gone or closed (by the client, a limit, the keepalive or the shutdown).
    Gone,
    /// `session.end`: the socket closes normally.
    Ended,
    /// An event failed (a settings store): the socket is dropped with no close frame.
    Failed,
}

async fn converse(socket: WebSocket, container: Arc<Container>, restart: CancellationToken) {
    let (sink, stream) = socket.split();
    let sink: Sink = Arc::new(tokio::sync::Mutex::new(Some(sink)));
    let (frames, mut received) = mpsc::channel(1);
    let mut reader = tokio::spawn(read(stream, Arc::clone(&sink), frames, restart));
    // Dropped (the shutdown's deadline), the conversation takes its reader with it.
    let _reader = AbortOnDrop(reader.abort_handle());
    let send: SendEvent = {
        let sink = Arc::clone(&sink);
        Arc::new(move |event: ServerEvent| {
            let sink = Arc::clone(&sink);
            async move {
                // Replies, voice and corrections run in parallel; one frame at a time.
                let text = serde_json::to_string(&event).map_err(|_| Closed)?;
                send_message(&sink, Message::Text(text.into())).await
            }
            .boxed()
        })
    };
    let send_audio: SendAudio = {
        let sink = Arc::clone(&sink);
        Arc::new(move |pcm: Bytes| {
            let sink = Arc::clone(&sink);
            async move { send_message(&sink, Message::Binary(pcm)).await }.boxed()
        })
    };
    let started = std::time::Instant::now();
    let session = ConversationSession::new(SessionDeps {
        send: Arc::clone(&send),
        send_audio,
        llm: Arc::clone(&container.llm),
        learner: Arc::clone(&container.learner),
        speech: Arc::clone(&container.speech),
        notebook: Arc::clone(&container.notebook) as Arc<dyn SessionNotebook>,
        clock: Arc::new(move || started.elapsed().as_secs_f64()),
        now: Arc::new(|| chrono::Local::now().fixed_offset()),
    });
    // Dropped before its close began, the conversation still closes: its note saved, its
    // providers let go, its tasks stopped.
    let _closes = CloseOnDrop(Arc::clone(&session));
    let outcome = loop {
        let Some(frame) = received.recv().await else {
            break Outcome::Gone;
        };
        match frame {
            Frame::Binary(audio) => session.audio(audio),
            Frame::Text(text) => match parse_client_event(&text) {
                Err(message) => {
                    let bad = ServerEvent::ErrorEvent(ErrorEvent {
                        v: PROTOCOL_VERSION,
                        code: ErrorCode::BadEvent,
                        message,
                        retryable: false,
                    });
                    if send(bad).await.is_err() {
                        break Outcome::Gone;
                    }
                }
                Ok(event) => match session.handle(event).await {
                    Ok(true) => {}
                    Ok(false) => break Outcome::Ended,
                    // The client went while it was being answered: that ends the session.
                    Err(SessionError::Closed(_)) => break Outcome::Gone,
                    Err(SessionError::Storage(_)) => break Outcome::Failed,
                },
            },
        }
    };
    match outcome {
        Outcome::Gone => {}
        Outcome::Ended => {
            let _ = close(&sink, NORMAL_CLOSURE, "").await;
        }
        Outcome::Failed => {
            tracing::error!("Exception in ASGI application");
            sink.lock().await.take();
            reader.abort();
        }
    }
    // The client may have gone while a reply was being sent: that ends the session too.
    session.close().await;
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, &mut reader).await;
    reader.abort();
    sink.lock().await.take();
}

/// Aborts a task when dropped.
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Closes a session at once when dropped (nothing if its close has begun).
struct CloseOnDrop(Arc<ConversationSession>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close_now();
    }
}

/// `future`'s output, or `None` once the shutdown asks the socket to close: a client that
/// stopped reading must not keep the reader from hearing it.
async fn unless_restarted<T>(
    restart: &CancellationToken,
    future: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = restart.cancelled() => None,
        value = future => Some(value),
    }
}

async fn send_message(sink: &Sink, message: Message) -> Result<(), Closed> {
    let mut sink = sink.lock().await;
    let Some(sink) = sink.as_mut() else {
        return Err(Closed);
    };
    sink.send(message).await.map_err(|_| Closed)
}

/// Sends the server's close frame.
async fn close(sink: &Sink, code: u16, reason: &str) -> Result<(), Closed> {
    send_message(
        sink,
        Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })),
    )
    .await
}

/// Flushes what tungstenite queued (the answer to a ping, the echo of a close).
async fn flush(sink: &Sink) {
    if let Some(sink) = sink.lock().await.as_mut() {
        let _ = sink.flush().await;
    }
}

/// Takes the frames off the socket: data goes to the session, pings and closes are answered,
/// the keepalive pings, and a broken limit or the shutdown closes the socket. A data frame the
/// session has not taken yet stops the reading, as uvicorn paused it: a client cannot queue
/// frames without end. When it returns, the session's loop ends and the socket is let go.
async fn read(
    mut stream: SplitStream<WebSocket>,
    sink: Sink,
    frames: mpsc::Sender<Frame>,
    restart: CancellationToken,
) {
    let mut next_ping = Instant::now() + PING_INTERVAL;
    let mut waiting: Option<(Bytes, Instant)> = None;
    let mut pending: Option<Frame> = None;
    let closing = loop {
        let wake = waiting
            .as_ref()
            .map_or(next_ping, |(_, deadline)| *deadline);
        tokio::select! {
            biased;
            () = restart.cancelled() => break Some((SERVICE_RESTART, String::new())),
            () = tokio::time::sleep_until(wake) => {
                if waiting.is_some() {
                    break Some((INTERNAL_ERROR, "keepalive ping timeout".to_owned()));
                }
                let payload = Bytes::copy_from_slice(&rand::random::<[u8; 4]>());
                match unless_restarted(&restart, send_message(&sink, Message::Ping(payload.clone())))
                    .await
                {
                    None => break Some((SERVICE_RESTART, String::new())),
                    Some(Err(_)) => break None,
                    Some(Ok(())) => {}
                }
                let now = Instant::now();
                waiting = Some((payload, now + PING_TIMEOUT));
                next_ping = now + PING_INTERVAL;
            }
            permit = frames.reserve(), if pending.is_some() => match (permit, pending.take()) {
                (Ok(permit), Some(frame)) => permit.send(frame),
                // The session's loop has ended.
                _ => break None,
            },
            message = stream.next(), if pending.is_none() => match message {
                None => break None,
                Some(Err(error)) => break broken(error),
                Some(Ok(Message::Text(text))) => pending = Some(Frame::Text(text)),
                Some(Ok(Message::Binary(audio))) => pending = Some(Frame::Binary(audio)),
                Some(Ok(Message::Ping(_))) => {
                    if unless_restarted(&restart, flush(&sink)).await.is_none() {
                        break Some((SERVICE_RESTART, String::new()));
                    }
                }
                Some(Ok(Message::Pong(payload))) => {
                    if waiting.as_ref().is_some_and(|(sent, _)| *sent == payload) {
                        waiting = None;
                    }
                }
                Some(Ok(Message::Close(_))) => {
                    let _ = unless_restarted(&restart, flush(&sink)).await;
                    break None;
                }
            },
        }
    };
    // No more events: the session's loop ends.
    drop(frames);
    // A client that stopped reading cannot hold these up: each is given a moment.
    if let Some((code, reason)) = closing {
        // The shutdown, a broken limit or a dead peer: the close goes out and the connection
        // ends at once, as uvicorn's shutdown and websockets' `fail` ended it.
        let _ = tokio::time::timeout(FINAL_WRITE, close(&sink, code, &reason)).await;
    }
    if let Ok(mut sink) = tokio::time::timeout(FINAL_WRITE, sink.lock()).await {
        sink.take();
    }
}

/// The close a broken frame calls for: 1009 for a message too big, 1007 for invalid UTF-8, 1002
/// for a frame against the protocol; `None` for a connection that failed otherwise.
fn broken(error: axum::Error) -> Option<(u16, String)> {
    let error = error.into_inner();
    if let Some(error) = error.downcast_ref::<tungstenite::Error>() {
        return match error {
            tungstenite::Error::Capacity(tungstenite::error::CapacityError::MessageTooLong {
                size,
                max_size,
            }) => Some((
                MESSAGE_TOO_BIG,
                format!("frame with {size} bytes exceeds limit of {max_size} bytes"),
            )),
            tungstenite::Error::Capacity(_) => Some((MESSAGE_TOO_BIG, String::new())),
            tungstenite::Error::Utf8(_) => Some((INVALID_DATA, String::new())),
            tungstenite::Error::Protocol(problem) => Some((PROTOCOL_ERROR, problem.to_string())),
            _ => None,
        };
    }
    if error.downcast_ref::<std::str::Utf8Error>().is_some() {
        return Some((INVALID_DATA, String::new()));
    }
    None
}
