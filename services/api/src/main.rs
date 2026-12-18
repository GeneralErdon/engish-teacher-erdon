//! `vt-api`: the voice-tutor api.
//!
//! - `vt-api`: serve, configured by the `VT_*` variables and `./.env`. A bad setting exits 1
//!   before binding, naming each variable. In local mode, the end of stdin begins the graceful
//!   shutdown, ended within 14 s (and a forced exit 20 s later); SIGTERM or Ctrl-C does in every
//!   mode, ended within 19 s.
//! - `vt-api openapi [PATH]`: the `OpenAPI` document, to `PATH` or stdout.
//! - `vt-api generate-key`: a new master key, base64, for `VT_SECRET_KEY`.

use std::io::Write as _;
use std::process::ExitCode;

use tokio::sync::mpsc;
use vt_api::adapters::secret_key;
use vt_api::config::Settings;
use vt_api::http::openapi::DOCUMENT;
use vt_api::lifeline::{FORCE_EXIT_AFTER, LIFELINE_SHUTDOWN, force_exit_after, watch_stdin};
use vt_api::server::{RUNTIME_CLOSE, SIGNAL_SHUTDOWN};
use vt_api::{logs, server};

const USAGE: &str = "usage: vt-api [openapi [PATH] | generate-key]";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => serve(),
        ["openapi"] => write_out(std::io::stdout().write_all(DOCUMENT.as_bytes())),
        ["openapi", path] => write_out(std::fs::write(path, DOCUMENT)),
        ["generate-key"] => write_out(writeln!(std::io::stdout(), "{}", secret_key::generate())),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn write_out(written: std::io::Result<()>) -> ExitCode {
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("vt-api: {error}");
            ExitCode::FAILURE
        }
    }
}

fn serve() -> ExitCode {
    let settings = match Settings::from_env() {
        Ok(settings) => settings,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let guard = match logs::init(settings.log_dir.as_deref(), settings.log_level) {
        Ok(guard) => guard,
        Err(error) => {
            eprintln!("vt-api: cannot log: {error}");
            return ExitCode::FAILURE;
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!("cannot start the runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    let code = runtime.block_on(run(settings));
    runtime.shutdown_timeout(RUNTIME_CLOSE);
    drop(guard);
    code
}

/// Why the api is asked to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// The desktop app closed our stdin (local mode), then.
    Stdin(std::time::Instant),
    /// `docker stop`'s SIGTERM, or the console closing on Windows.
    Asked,
    /// Ctrl-C: a second one stops waiting for the open requests, as uvicorn's did.
    Interrupt,
}

impl Stop {
    /// When the shutdown must have ended, leaving the runtime its close before the exit.
    fn deadline(self) -> tokio::time::Instant {
        match self {
            Stop::Stdin(closed_at) => {
                tokio::time::Instant::from_std(closed_at) + LIFELINE_SHUTDOWN - RUNTIME_CLOSE
            }
            Stop::Asked | Stop::Interrupt => {
                tokio::time::Instant::now() + SIGNAL_SHUTDOWN - RUNTIME_CLOSE
            }
        }
    }
}

async fn run(settings: Settings) -> ExitCode {
    let process = std::process::id();
    tracing::info!("Started server process [{process}]");
    let (ask_stop, mut stop_asked) = mpsc::unbounded_channel::<Stop>();
    if settings.local() {
        // The desktop app closes our stdin to stop us, and so does its crash. A shutdown that
        // hangs then is ended anyway: no api outlives the app.
        let ended = ask_stop.clone();
        watch_stdin(None, move || {
            let _ = ended.send(Stop::Stdin(std::time::Instant::now()));
            let _ = force_exit_after(FORCE_EXIT_AFTER, |code| std::process::exit(code));
        });
    }
    if let Err(error) = watch_signals(ask_stop) {
        tracing::error!("cannot watch the stop signals: {error}");
        return ExitCode::FAILURE;
    }

    let api = match server::start(settings).await {
        Ok(api) => api,
        Err(error) => {
            tracing::error!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let deadline = stop_asked
        .recv()
        .await
        .map_or_else(|| Stop::Asked.deadline(), Stop::deadline);
    let forced = async {
        while let Some(stop) = stop_asked.recv().await {
            if stop == Stop::Interrupt {
                return;
            }
        }
        std::future::pending::<()>().await;
    };
    // A forced quit drops the shutdown where it waits: what the container opened is closed
    // then, and the runtime's end cancels the rest.
    let code = tokio::select! {
        shut = api.shutdown_by(deadline) => match shut {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                tracing::error!("{error}");
                ExitCode::FAILURE
            }
        },
        () = forced => ExitCode::FAILURE,
    };
    tracing::info!("Finished server process [{process}]");
    code
}

/// SIGTERM (`docker stop`) and Ctrl-C ask for the graceful shutdown, as they asked uvicorn, every
/// time they come.
fn watch_signals(ask_stop: mpsc::UnboundedSender<Stop>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        tokio::spawn(async move {
            loop {
                let stop = tokio::select! {
                    Some(()) = terminate.recv() => Stop::Asked,
                    Some(()) = interrupt.recv() => Stop::Interrupt,
                    else => return,
                };
                if ask_stop.send(stop).is_err() {
                    return;
                }
            }
        });
    }
    #[cfg(not(unix))]
    {
        let mut interrupt = tokio::signal::windows::ctrl_c()?;
        let mut close = tokio::signal::windows::ctrl_close()?;
        tokio::spawn(async move {
            loop {
                let stop = tokio::select! {
                    Some(()) = close.recv() => Stop::Asked,
                    Some(()) = interrupt.recv() => Stop::Interrupt,
                    else => return,
                };
                if ask_stop.send(stop).is_err() {
                    return;
                }
            }
        });
    }
    Ok(())
}
