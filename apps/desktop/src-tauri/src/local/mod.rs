//! The all-in-one app's local backend (cargo feature `local-backend`): the app starts the api on
//! this computer, watches it, restarts it, and stops it on exit (spec: "Tauri: the local
//! backend").
//!
//! The decisions live in the pure, tested modules (`command`, `env`, `health`, `lifecycle`,
//! `logs`, `port`, `restart`, `tail`, and the shared `backend::{choice, state}`). This file and
//! `process.rs` wire them into Tauri and a real process tree, so they are excluded from coverage,
//! as `shell.rs` is, and checked by the real-engine suite and the manual checklist.

pub mod command;
pub mod env;
pub mod health;
pub mod lifecycle;
pub mod logs;
pub mod port;
pub mod process;
pub mod restart;
pub mod tail;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager as _, Runtime};

use crate::backend::choice::{self, SavedChoice};
use crate::backend::state::{Choice, LocalBackend, State};
use command::ApiCommand;
use env::ApiPaths;
use lifecycle::{Lifecycle, OnExit};
use process::Api;

/// The event every change of the local backend is announced with.
pub const EVENT: &str = "local-backend";
/// How long the api may take to answer its health check after it starts.
const START_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(250);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(1);
/// How long the api gets to write the open conversation's note and stop its engines.
const STOP_GRACE: Duration = Duration::from_secs(15);
const CONSOLE_LOG: &str = "api-console.log";
const CONSOLE_LOG_MAX: u64 = 5 * 1024 * 1024;
const LOG_LINES: usize = 12;

/// The local backend's manager, kept in Tauri's state.
pub struct Manager {
    shared: Arc<Shared>,
}

struct Shared {
    emit: Box<dyn Fn(&LocalBackend) + Send + Sync>,
    command: ApiCommand,
    paths: ApiPaths,
    choice_file: PathBuf,
    lives: Mutex<Lifecycle<Api>>,
    /// One switch at a time (restart, this computer, another server, exit): a start never
    /// overlaps the stop before it, so two apis never share one database.
    switching: tokio::sync::Mutex<()>,
}

/// Registers the commands and the single-instance plugin (first, as it must be).
pub fn register<R: Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            // A second launch: the running window comes to the front; no second api starts.
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .invoke_handler(tauri::generate_handler![
            local_backend,
            restart_local_backend,
            use_this_computer,
            use_another_server,
            open_logs
        ])
}

/// Builds the manager and starts the api unless another server is the saved choice.
///
/// # Errors
///
/// When the app's folders cannot be found or made.
pub fn setup<R: Runtime>(app: &tauri::App<R>) -> tauri::Result<()> {
    let resolver = app.path();
    let data_dir = resolver.app_data_dir()?;
    std::fs::create_dir_all(&data_dir)?;
    let choice_file = resolver.app_config_dir()?.join("backend.json");
    let (command, engines_dir) = if cfg!(debug_assertions) {
        let repo = repository();
        (
            command::from_repository(
                &repo,
                &data_dir,
                std::env::var_os("VT_DEV_API_BIN").map(PathBuf::from),
            ),
            repo.join(".engines"),
        )
    } else {
        let resources = resolver.resource_dir()?;
        (
            command::bundled(&resources, &data_dir),
            resources.join("engines"),
        )
    };
    let documents = resolver.document_dir().ok();
    let paths = env::api_paths(&data_dir, documents.as_deref(), engines_dir);
    let saved = choice::load(&choice_file, Choice::ThisComputer);
    let handle = app.handle().clone();
    let shared = Arc::new(Shared {
        emit: Box::new(move |backend| {
            let _ = handle.emit(EVENT, backend);
        }),
        lives: Mutex::new(Lifecycle::new(backend_of(&saved, &paths.log_dir))),
        switching: tokio::sync::Mutex::new(()),
        command,
        paths,
        choice_file,
    });
    if saved.choice == Choice::ThisComputer {
        start(&shared);
    }
    app.manage(Manager { shared });
    Ok(())
}

/// On exit: the api gets its grace period, then whatever is left of its tree ends.
pub fn on_event<R: Runtime>(app: &AppHandle<R>, event: &tauri::RunEvent) {
    if let tauri::RunEvent::Exit = event
        && let Some(manager) = app.try_state::<Manager>()
    {
        let shared = Arc::clone(&manager.shared);
        tauri::async_runtime::block_on(async move {
            let _switch = shared.switching.lock().await;
            stop(&shared, State::Off).await;
        });
    }
}

fn repository() -> PathBuf {
    // apps/desktop/src-tauri → the repository root.
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn backend_of(saved: &SavedChoice, log_dir: &Path) -> LocalBackend {
    LocalBackend {
        choice: saved.choice,
        state: State::Off,
        url: None,
        server: saved.server.clone(),
        message: None,
        log_dir: log_dir.to_string_lossy().into_owned(),
        token: None,
    }
}

fn lives(shared: &Shared) -> MutexGuard<'_, Lifecycle<Api>> {
    shared.lives.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Announces a change. Called with the lives locked, so the UI gets changes in order.
fn announce(shared: &Shared, backend: Option<LocalBackend>) {
    if let Some(backend) = backend {
        (shared.emit)(&backend);
    }
}

/// Changes what the UI sees while `life` is current, and announces it.
fn update(shared: &Shared, life: u64, change: impl FnOnce(&mut LocalBackend)) {
    let mut lives = lives(shared);
    let backend = lives.update(life, change);
    announce(shared, backend);
}

/// Starts a new life of the api: a watcher spawns it, waits for it, and restarts it.
fn start(shared: &Arc<Shared>) {
    let life = {
        let mut lives = lives(shared);
        let (life, backend) = lives.begin();
        announce(shared, Some(backend));
        life
    };
    let shared = Arc::clone(shared);
    tauri::async_runtime::spawn(async move { watch(&shared, life).await });
}

/// Stops the api (if it runs); `state` is shown unless a newer life began meanwhile.
async fn stop(shared: &Shared, state: State) {
    let (life, api) = lives(shared).end();
    if let Some(api) = api {
        api.stop(STOP_GRACE).await;
    }
    update(shared, life, |backend| {
        backend.state = state;
        backend.url = None;
        backend.message = None;
    });
}

async fn watch(shared: &Shared, life: u64) {
    loop {
        let Ok(port) = port::free_port() else {
            fail(shared, life, "No free port on this computer for the api.");
            return;
        };
        let log_file = shared.paths.log_dir.join(CONSOLE_LOG);
        let _ = logs::rotate(&log_file, CONSOLE_LOG_MAX);
        let _ = logs::mark(&log_file);
        let environment = env::api_environment(&shared.paths, port);
        match process::spawn(&shared.command, &environment, &log_file) {
            Ok(api) => {
                let unwanted = lives(shared).adopt(life, api).err();
                if let Some(api) = unwanted {
                    api.stop(STOP_GRACE).await; // a newer life began meanwhile
                    return;
                }
            }
            Err(error) => {
                let why = logs::spawn_failure(&shared.command.program, &error);
                fail(shared, life, &why);
                return;
            }
        }
        let exit = match await_ready(shared, life, port).await {
            Started::Ready => wait_for_exit(shared, life).await,
            Started::Exited(exit) => exit,
            Started::Over => return,
        };
        match exit {
            Some(OnExit::Restart) => update(shared, life, |backend| {
                backend.state = State::Starting;
                backend.url = None;
            }),
            Some(OnExit::GiveUp) => {
                fail(shared, life, "The api stopped again and again.");
                return;
            }
            None => return,
        }
    }
}

enum Started {
    Ready,
    /// It exited before it answered: what the restart policy says (`None`: superseded).
    Exited(Option<OnExit>),
    /// Superseded, or it did not answer in time (reported).
    Over,
}

/// Polls `/healthz` until the api answers (then `Ready`), exits, or takes too long.
async fn await_ready(shared: &Shared, life: u64, port: u16) -> Started {
    let started = Instant::now();
    loop {
        if !lives(shared).is_current(life) {
            return Started::Over;
        }
        let healthy = tokio::task::spawn_blocking(move || health::healthy(port, HEALTH_TIMEOUT))
            .await
            .unwrap_or(false);
        let timed_out = {
            let mut lives = lives(shared);
            if healthy {
                let backend = lives.update(life, |backend| {
                    backend.state = State::Ready;
                    backend.url = Some(format!("http://127.0.0.1:{port}"));
                    backend.message = None;
                });
                let ready = backend.is_some();
                announce(shared, backend);
                return if ready { Started::Ready } else { Started::Over };
            }
            // A port taken meanwhile ends the api at once: like any exit, it is started again.
            if lives.api_mut(life).and_then(Api::exited).is_some() {
                return Started::Exited(lives.on_exit(life, Instant::now()));
            }
            if started.elapsed() > START_TIMEOUT {
                Some(lives.take(life))
            } else {
                None
            }
        };
        if let Some(api) = timed_out {
            if let Some(api) = api {
                api.stop(Duration::ZERO).await;
            }
            fail(shared, life, "The api did not answer in time.");
            return Started::Over;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Waits for the running api to exit on its own: what the restart policy says then, or `None`
/// once a newer life began.
async fn wait_for_exit(shared: &Shared, life: u64) -> Option<OnExit> {
    loop {
        tokio::time::sleep(POLL).await;
        let mut lives = lives(shared);
        if !lives.is_current(life) {
            return None;
        }
        if lives.api_mut(life).and_then(Api::exited).is_some() {
            return lives.on_exit(life, Instant::now());
        }
    }
}

fn fail(shared: &Shared, life: u64, what: &str) {
    let log = tail::tail_lines(&shared.paths.log_dir.join(CONSOLE_LOG), LOG_LINES);
    let message = logs::failure_message(what, logs::after_last_marker(&log));
    update(shared, life, |backend| {
        backend.state = State::Failed;
        backend.url = None;
        backend.message = Some(message);
    });
}

fn save_choice(shared: &Shared, choice: Choice, server: Option<String>) -> Result<(), String> {
    let saved = SavedChoice { choice, server };
    choice::save(&shared.choice_file, &saved).map_err(|error| error.to_string())?;
    let mut lives = lives(shared);
    let backend = lives.choose(saved.choice, saved.server);
    announce(shared, Some(backend));
    Ok(())
}

fn current(shared: &Shared) -> LocalBackend {
    lives(shared).backend().clone()
}

#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri hands commands their state by value"
)]
fn local_backend(manager: tauri::State<'_, Manager>) -> LocalBackend {
    current(&manager.shared)
}

#[tauri::command]
async fn restart_local_backend(manager: tauri::State<'_, Manager>) -> Result<LocalBackend, String> {
    let shared = Arc::clone(&manager.shared);
    let _switch = shared.switching.lock().await;
    if current(&shared).choice == Choice::ThisComputer {
        stop(&shared, State::Starting).await;
        lives(&shared).reset_restarts();
        start(&shared);
    }
    Ok(current(&shared))
}

#[tauri::command]
async fn use_this_computer(manager: tauri::State<'_, Manager>) -> Result<LocalBackend, String> {
    let shared = Arc::clone(&manager.shared);
    let _switch = shared.switching.lock().await;
    save_choice(&shared, Choice::ThisComputer, None)?;
    let idle = {
        let lives = lives(&shared);
        !lives.has_api() && matches!(lives.backend().state, State::Off | State::Failed)
    };
    if idle {
        lives(&shared).reset_restarts();
        start(&shared);
    }
    Ok(current(&shared))
}

#[tauri::command]
async fn use_another_server(
    server: String,
    manager: tauri::State<'_, Manager>,
) -> Result<LocalBackend, String> {
    let shared = Arc::clone(&manager.shared);
    let _switch = shared.switching.lock().await;
    save_choice(&shared, Choice::AnotherServer, Some(server))?;
    stop(&shared, State::Off).await;
    Ok(current(&shared))
}

#[tauri::command]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri hands commands their state by value"
)]
fn open_logs(manager: tauri::State<'_, Manager>) -> Result<(), String> {
    tauri_plugin_opener::open_path(&manager.shared.paths.log_dir, None::<&str>)
        .map_err(|error| error.to_string())
}
