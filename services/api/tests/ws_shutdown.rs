//! The api's shutdown with a conversation whose client has stopped reading (Review Focus 5, the
//! final review of milestone 2): the api as the binary serves it (`server::start`, the production
//! wiring), its providers fakes on threads of their own, its every log line captured.
//!
//! Since milestone 3 (Task 20) the conversation's note is the real notebook's: one file in
//! `VT_NOTES_DIR/sessions` once the shutdown is over (milestone 2 counted the stand-in's log
//! line). That it is written before the container closes is `http_app.rs`'
//! `a_conversation_open_when_the_api_stops_is_saved` and `lifeline_process.rs`' saved folder.
//!
//! The client finishes the handshake, starts a spoken conversation, then reads nothing more, and
//! neither drains nor drops its connection, while the tutor's voice streams without end: the
//! socket's send buffer fills, and the voice's send waits on it. The keepalive's ping, 20 s after
//! the accept, then waits behind that send. Python's shutdown cancelled the route's task, which
//! reached `finally: await session.close()` (ws.py:61-66): the conversation's note was saved
//! once, its provider let go, and nothing of it ran on.
//!
//! On a paused clock (the runtime kept busy, the clock moved by the test): the keepalive's 20 s
//! and the shutdown's 12 s pass at once. On its own test binary: the capture is the process's
//! default subscriber, which alone sees the note a cut-short close saves on a thread of its own.
//! The provider gate is the container's own, out of reach of a test through `server::start`.

mod support;
mod ws_support;

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use futures::FutureExt as _;
use support::{Logs, capture_into};
use tempfile::TempDir;
use url::Url;
use vt_api::config::Settings;
use vt_api::server::{self, GRACEFUL_SHUTDOWN};
use vt_contracts::llm::ProviderKind;
use ws_support::{Polled, RawSocket, TEXT, TIMEOUT};

/// In the corrections task's system prompt, never in the reply's.
const CORRECTION_MARKER: &str = "corrections as JSON";

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A request's head and body, read whole; `None` if the connection ends first.
fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Vec<u8>> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(body)
}

/// Serves each connection of `listener` with `answer`, on a thread of its own.
fn serve_with(listener: TcpListener, answer: impl Fn(TcpStream) + Send + Sync + 'static) {
    let answer = Arc::new(answer);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let answer = Arc::clone(&answer);
            thread::spawn(move || answer(stream));
        }
    });
}

/// How many requests a fake holds, and how many of them the api let go of.
#[derive(Default)]
struct Held {
    counts: Mutex<(usize, usize)>,
    changed: Condvar,
}

impl Held {
    fn bump(&self, held: bool) {
        let mut counts = lock(&self.counts);
        if held {
            counts.0 += 1;
        } else {
            counts.1 += 1;
        }
        self.changed.notify_all();
    }

    fn held(&self) -> usize {
        lock(&self.counts).0
    }

    fn let_go(&self) -> usize {
        lock(&self.counts).1
    }
}

/// An OpenAI-compatible chat server: a reply streamed at once ("Nice! What did you do?"), and
/// each correction held until the api lets go of it.
struct Chat {
    base_url: String,
    corrections: Arc<Held>,
}

impl Chat {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the chat");
        let base_url = format!("http://{}/v1", listener.local_addr().expect("an address"));
        let corrections = Arc::new(Held::default());
        let held = Arc::clone(&corrections);
        serve_with(listener, move |stream| {
            let Ok(mut writer) = stream.try_clone() else {
                return;
            };
            let mut reader = BufReader::new(stream);
            let Some(body) = read_request(&mut reader) else {
                return;
            };
            if String::from_utf8_lossy(&body).contains(CORRECTION_MARKER) {
                held.bump(true);
                let mut rest = [0_u8; 64];
                while matches!(reader.read(&mut rest), Ok(read) if read > 0) {}
                held.bump(false);
                return;
            }
            let chunk = |text: &str| {
                let delta =
                    serde_json::json!({"choices": [{"index": 0, "delta": {"content": text}}]});
                format!("data: {delta}\n\n")
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{}{}data: [DONE]\n\n",
                chunk("Nice"),
                chunk("! What did you do?"),
            );
            let _ = writer.write_all(reply.as_bytes());
            let _ = writer.flush();
        });
        Self {
            base_url,
            corrections,
        }
    }
}

/// An OpenAI-compatible voice server that speaks without end: each `audio/speech` answers a
/// 1 GiB PCM body, written as fast as the api reads it, until the api lets go of it.
struct EndlessVoice {
    base_url: String,
    /// Bytes of voice written so far.
    written: Arc<AtomicUsize>,
    /// Requests the api let go of.
    let_go: Arc<AtomicUsize>,
}

impl EndlessVoice {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the voice");
        let base_url = format!("http://{}/v1", listener.local_addr().expect("an address"));
        let written = Arc::new(AtomicUsize::new(0));
        let let_go = Arc::new(AtomicUsize::new(0));
        let (counted, ended) = (Arc::clone(&written), Arc::clone(&let_go));
        serve_with(listener, move |stream| {
            let Ok(mut writer) = stream.try_clone() else {
                return;
            };
            let mut reader = BufReader::new(stream);
            if read_request(&mut reader).is_none() {
                return;
            }
            let head = "HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\n\
                        content-length: 1073741824\r\n\r\n";
            if writer.write_all(head.as_bytes()).is_err() {
                ended.fetch_add(1, Ordering::SeqCst);
                return;
            }
            let silence = vec![0_u8; 64 * 1024];
            while writer.write_all(&silence).is_ok() {
                counted.fetch_add(silence.len(), Ordering::SeqCst);
            }
            ended.fetch_add(1, Ordering::SeqCst);
        });
        Self {
            base_url,
            written,
            let_go,
        }
    }
}

fn refused_url() -> Url {
    let probe = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let address = probe.local_addr().expect("an address");
    drop(probe);
    Url::parse(&format!("http://{address}/v1")).expect("a URL")
}

/// Keeps the runtime busy, so the paused clock moves only when the test advances it: the
/// runtime never parks, and polls the sockets on each of its yields.
struct Spinner(tokio::task::JoinHandle<()>);

impl Spinner {
    fn start() -> Self {
        Self(tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        }))
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Lets every other task run for a while, the clock still.
async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

/// Lets the other tasks run, the clock still, until `condition` holds or `within` of real time
/// has passed; whether it held.
async fn real_wait(within: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        settle().await;
    }
}

/// uvicorn's `ws_ping_interval`: the api's keepalive pings this long after the accept.
const PING_INTERVAL: Duration = Duration::from_secs(20);

#[tokio::test(start_paused = true)]
#[allow(clippy::too_many_lines, reason = "one scenario, step by step")]
async fn a_shutdown_while_the_client_has_stopped_reading_still_closes_the_conversation() {
    // Every thread's log, the note-saving thread's included.
    let logs = Logs::default();
    let dispatch = capture_into(&logs, async {
        tracing::dispatcher::get_default(tracing::Dispatch::clone)
    })
    .now_or_never()
    .expect("a future that is ready at once");
    tracing::dispatcher::set_global_default(dispatch).expect("the only test of this binary");

    let chat = Chat::start();
    let voice = EndlessVoice::start();
    let folder = TempDir::new().expect("a temporary folder");
    let dir = folder.path();
    let settings = Settings {
        host: "127.0.0.1".to_owned(),
        port: 0,
        database_url: format!("sqlite:///{}", dir.join("voice-tutor.db").display()),
        secret_key: None,
        secret_key_file: dir.join("secret.key"),
        keyring: false,
        notes_dir: dir.join("notes"),
        llm_provider: ProviderKind::OpenaiCompatible,
        llm_base_url: Url::parse(&chat.base_url).expect("a URL"),
        llm_model: "m".to_owned(),
        stt_base_url: refused_url(),
        stt_gpu_base_url: refused_url(),
        tts_base_url: Url::parse(&voice.base_url).expect("a URL"),
        ..Settings::defaults()
    };
    let _spinner = Spinner::start();
    let api = server::start(settings)
        .await
        .unwrap_or_else(|error| panic!("the api does not start: {error}"));
    let address: SocketAddr = api.local_addr();

    // A spoken turn; from now on the client reads nothing, and the voice fills the socket.
    let mut socket = RawSocket::open(address, "/ws/session").await;
    socket
        .send(
            TEXT,
            true,
            br#"{"type": "session.start", "v": 1, "speak": true}"#,
        )
        .await;
    socket
        .send(
            TEXT,
            true,
            br#"{"type": "input.text", "v": 1, "text": "I have went to the beach"}"#,
        )
        .await;
    let correction_held = real_wait(TIMEOUT, || chat.corrections.held() >= 1).await;
    assert!(correction_held, "the correction never reached the provider");
    let (mut last, mut since) = (0, Instant::now());
    let stalled = real_wait(Duration::from_secs(15), || {
        let now = voice.written.load(Ordering::SeqCst);
        if now != last {
            (last, since) = (now, Instant::now());
        }
        now > 0 && since.elapsed() >= Duration::from_millis(500)
    })
    .await;
    assert!(stalled, "the voice never stalled");
    // The keepalive's ping comes, and waits behind the voice's send.
    tokio::time::advance(PING_INTERVAL + Duration::from_secs(1)).await;
    settle().await;

    let began = tokio::time::Instant::now();
    let shutting_down = tokio::spawn(api.shutdown());
    while !shutting_down.is_finished() {
        assert!(
            began.elapsed() < GRACEFUL_SHUTDOWN * 3,
            "the shutdown still runs after {:?}",
            began.elapsed()
        );
        tokio::time::advance(Duration::from_millis(250)).await;
        settle().await;
    }
    let shut_down = shutting_down.await.expect("the shutdown ran");
    let took = began.elapsed();
    // What the conversation started is let go of (at once, or very soon).
    let correction_let_go =
        real_wait(Duration::from_secs(2), || chat.corrections.let_go() >= 1).await;
    let voice_let_go = real_wait(Duration::from_secs(2), || {
        voice.let_go.load(Ordering::SeqCst) >= 1
    })
    .await;
    // The socket is let go of too: what it holds, then its end.
    let socket_ended = real_wait(Duration::from_secs(5), || {
        loop {
            match socket.try_frame() {
                Polled::Frame(_) => {}
                Polled::Nothing => return false,
                Polled::Ended => return true,
            }
        }
    })
    .await;

    let notes: Vec<std::path::PathBuf> = std::fs::read_dir(dir.join("notes").join("sessions"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        notes.len(),
        1,
        "the conversation's note was saved {} time(s), not once: {notes:?}",
        notes.len()
    );
    let note = std::fs::read_to_string(&notes[0]).expect("the note");
    assert!(note.contains("**You:** I have went to the beach"), "{note}");
    assert!(shut_down.is_ok(), "{shut_down:?}");
    assert!(
        took <= GRACEFUL_SHUTDOWN + Duration::from_secs(5),
        "the shutdown took {took:?}"
    );
    assert!(
        correction_let_go,
        "the correction still runs after the shutdown"
    );
    assert!(
        voice_let_go,
        "the tutor's voice still runs after the shutdown"
    );
    assert!(
        socket_ended,
        "the conversation's socket is still open after the shutdown"
    );
}
