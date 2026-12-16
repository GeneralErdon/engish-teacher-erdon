//! Serving the api: the binary's server, and the entry point an embedding app (Android, in
//! project 2) calls in-process.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::serve::{Listener, ListenerExt as _};
use http::{StatusCode, Version};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

use crate::app;
use crate::config::Settings;
use crate::container::{Resources, StartError, build_container};
use crate::http::errors::ApiError;
use crate::http::ws::{self, Conversations};
use crate::realtime::session::notes_written;
use crate::services::notebook::NotebookService;

/// An open conversation's note is written on shutdown: longer than the session's 10 s close
/// grace, within the 15 s the desktop app waits in all.
pub const GRACEFUL_SHUTDOWN: Duration = Duration::from_secs(12);

/// After the graceful shutdown gave up, how long the cancelled requests get to answer.
const CANCELLED_CLOSE: Duration = Duration::from_secs(1);
/// How long the notes of conversations dropped at the deadline get to be written.
const NOTES_GRACE: Duration = Duration::from_secs(3);

/// The requests being answered, and the signal that cancels them.
struct Requests {
    running: AtomicUsize,
    cancel: watch::Sender<bool>,
}

/// One running request, counted until dropped.
struct Running<'a>(&'a AtomicUsize);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The listener served on. The server drops it once it stops accepting, and `_closed` goes with
/// it: its receiver learns that the socket is closed.
struct Accepting<L> {
    listener: L,
    _closed: oneshot::Sender<()>,
}

impl<L: Listener> Listener for Accepting<L> {
    type Io = L::Io;
    type Addr = L::Addr;

    fn accept(&mut self) -> impl Future<Output = (Self::Io, Self::Addr)> + Send {
        self.listener.accept()
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

/// The api, serving on its own task. Dropped without [`RunningApi::shutdown`], it stops taking
/// connections (its stop signal goes with it) and closes its container at once; requests still
/// running then finish without it.
pub struct RunningApi {
    local_addr: SocketAddr,
    stop: oneshot::Sender<()>,
    serving: JoinHandle<std::io::Result<()>>,
    /// Ends once the listening socket is closed.
    accepting: oneshot::Receiver<()>,
    requests: Arc<Requests>,
    notebook: Arc<NotebookService>,
    resources: Resources,
    conversations: Arc<Conversations>,
}

impl RunningApi {
    /// The address it serves on (the port chosen when `VT_PORT` asked for 0).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Stops taking connections, lets the open requests and conversations finish for up to
    /// [`GRACEFUL_SHUTDOWN`] (then cancels them; their notes are written then) while the engines
    /// still run, then closes the note-taker and the model downloads together (each within the
    /// note-taker's writes grace) with the engines stopping beside them, then what the container
    /// opened.
    ///
    /// # Errors
    /// Serving had stopped with an error.
    pub async fn shutdown(self) -> Result<(), StartError> {
        let Self {
            stop,
            mut serving,
            accepting,
            requests,
            notebook,
            resources,
            conversations,
            ..
        } = self;
        let deadline = tokio::time::Instant::now() + GRACEFUL_SHUTDOWN;
        let _ = stop.send(());
        // uvicorn closed its sockets as it logged the line: no connection is taken after it.
        let _ = tokio::time::timeout_at(deadline, accepting).await;
        tracing::info!("Shutting down");
        // Open conversations are closed with 1012 at once, as uvicorn's shutdown closed them;
        // each then closes its session (its corrections' grace, its note).
        conversations.restart_all();
        let served = tokio::time::timeout_at(deadline, &mut serving).await.ok();
        if served.is_none() {
            tracing::error!(
                "Cancel {} running task(s), timeout graceful shutdown exceeded",
                requests.running.load(Ordering::SeqCst)
            );
            requests.cancel.send_replace(true);
        }
        let closed = tokio::time::timeout_at(deadline, conversations.closed())
            .await
            .is_ok();
        if !closed {
            // Still closing at the deadline: dropped, their close's guard saves each note.
            conversations.abort_all();
        }
        // The cancelled requests and the dropped conversations share one last window, so that
        // the worst case stays under the lifeline's forced exit.
        let cancelled_close = tokio::time::Instant::now() + CANCELLED_CLOSE;
        let served = match served {
            Some(served) => served,
            None => {
                if let Ok(served) = tokio::time::timeout_at(cancelled_close, &mut serving).await {
                    served
                } else {
                    serving.abort();
                    Ok(Ok(()))
                }
            }
        };
        if !closed {
            let _ = tokio::time::timeout_at(cancelled_close, conversations.closed()).await;
        }
        tracing::info!("Waiting for application shutdown.");
        // The notes of conversations cut short are written while the note-taker stops (its
        // answered writes finish) and the downloads stop, before the clients and the database
        // close; the engines stop beside them (terminated, killed after 5 s, reaped): 12 + 1 + 5
        // s at worst, plus the reap. Nothing here needs the engines any more.
        tokio::join!(
            notes_written(NOTES_GRACE),
            notebook.close(),
            resources.close()
        );
        drop(resources);
        tracing::info!("Application shutdown complete.");
        match served {
            Ok(result) => result.map_err(StartError::Serve),
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(_) => Ok(()),
        }
    }

    /// Waits until serving stops by itself (it does not, but for an error).
    pub async fn wait(self) {
        let _ = self.serving.await;
    }
}

/// Opens the container, binds `host:port` and serves on a spawned task.
///
/// # Errors
/// The master key or the database cannot be used, or the address cannot be bound.
pub async fn start(settings: Settings) -> Result<RunningApi, StartError> {
    let (container, resources) = build_container(&settings).await?;
    let address = if settings.host.contains(':') {
        format!("[{}]:{}", settings.host, settings.port)
    } else {
        format!("{}:{}", settings.host, settings.port)
    };
    let bound = match TcpListener::bind((settings.host.as_str(), settings.port)).await {
        Ok(listener) => listener.local_addr().map(|local| (listener, local)),
        Err(error) => Err(error),
    };
    // On an error the resources are dropped here: the database is closed again.
    let (listener, local_addr) = bound.map_err(|error| StartError::Bind { address, error })?;

    let requests = Arc::new(Requests {
        running: AtomicUsize::new(0),
        cancel: watch::Sender::new(false),
    });
    let conversations = Arc::new(Conversations::default());
    let notebook = Arc::clone(&container.notebook);
    let (closed, accepting) = oneshot::channel::<()>();
    let listener = Accepting {
        listener,
        _closed: closed,
    }
    // Each connection without Nagle's delay, as asyncio's for uvicorn: a conversation's small
    // frames go out at once. The connection info is the remote address, as for a bare
    // `TcpListener`.
    .tap_io(|tcp| {
        if let Err(error) = tcp.set_nodelay(true) {
            tracing::debug!("TCP_NODELAY not set: {error}");
        }
    });
    let app = app::router_with(&settings, container, None, Arc::clone(&conversations)).layer(
        axum::middleware::from_fn_with_state(Arc::clone(&requests), access),
    );
    let (stop, stopped) = oneshot::channel::<()>();
    let serving = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = stopped.await;
        })
        .await
    });
    tracing::info!("vt-api running on http://{local_addr} (Press CTRL+C to quit)");
    Ok(RunningApi {
        local_addr,
        stop,
        serving,
        accepting,
        requests,
        notebook,
        resources,
        conversations,
    })
}

/// uvicorn's access line, once the answer is ready; a request still running when the graceful
/// shutdown gives up is cancelled (a bare 500, as uvicorn answered a cancelled task).
async fn access(
    State(requests): State<Arc<Requests>>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let target = request
        .uri()
        .path_and_query()
        .map_or_else(|| request.uri().path().to_owned(), ToString::to_string);
    let version = match request.version() {
        Version::HTTP_09 => "0.9",
        Version::HTTP_10 => "1.0",
        Version::HTTP_2 => "2",
        Version::HTTP_3 => "3",
        _ => "1.1",
    };
    let websocket = ws::is_upgrade(request.headers());
    requests.running.fetch_add(1, Ordering::SeqCst);
    let running = Running(&requests.running);
    let mut cancel = requests.cancel.subscribe();
    let response = tokio::select! {
        response = next.run(request) => response,
        _ = cancel.wait_for(|cancelled| *cancelled) => ApiError::Internal.into_response(),
    };
    drop(running);
    if response.extensions().get::<ws::Unlogged>().is_some() {
        // websockets refused the handshake before the app ran: uvicorn logged nothing.
    } else if websocket {
        // uvicorn's WebSocket lines: accepted, or the HTTP answer the handshake got.
        if response.status() == StatusCode::SWITCHING_PROTOCOLS {
            tracing::info!(target: "vt_api::access", "{client} - \"WebSocket {target}\" [accepted]");
        } else {
            tracing::info!(
                target: "vt_api::access",
                "{client} - \"WebSocket {target}\" {}",
                response.status().as_u16()
            );
        }
    } else {
        tracing::info!(
            target: "vt_api::access",
            "{client} - \"{method} {target} HTTP/{version}\" {}",
            response.status().as_u16()
        );
    }
    response
}
