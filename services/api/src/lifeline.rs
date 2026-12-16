//! The stdin lifeline of local mode: the desktop app holds the api's stdin open, and closes it to
//! ask the api to stop. A crash of the app closes it too, so the api never outlives the app.

use std::io::{ErrorKind, Read};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// After stdin ended, the api exits by itself (code 1) if it is still running: past its own
/// deadline ([`LIFELINE_SHUTDOWN`]), for a shutdown that hangs anyway. The app's 15 s kill dies
/// with the app when the app crashes; on Linux nothing else would end such an api.
pub const FORCE_EXIT_AFTER: Duration = Duration::from_secs(20);

/// From stdin's end to the process's exit, everything included (the conversations' 12 s, the
/// tail, the database's close and the runtime's 1 s close): inside the desktop app's 15 s
/// `STOP_GRACE`, after which it kills the api's group or job.
pub const LIFELINE_SHUTDOWN: Duration = Duration::from_secs(14);

const CHUNK: usize = 4096;

/// Starts a thread that reads `stream` (the process's stdin when `None`) until it ends or fails,
/// then calls `on_end` once. Whatever the parent writes is ignored; no stdin at all is an end.
///
/// # Panics
/// When the system cannot start a thread.
pub fn watch_stdin(
    stream: Option<Box<dyn Read + Send>>,
    on_end: impl FnOnce() + Send + 'static,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("stdin-lifeline".to_owned())
        .spawn(move || {
            // A closed descriptor 0 is reopened on /dev/null before `main`, and std reads a bad
            // descriptor as the end: both are an end at the first read.
            let mut stream = stream.unwrap_or_else(|| Box::new(std::io::stdin()));
            let mut buffer = [0; CHUNK];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    // A broken, closed or unreadable stdin can never deliver its end: it is one.
                    Err(_) => break,
                }
            }
            on_end();
        })
        .expect("the stdin lifeline's thread starts")
}

/// A pending forced exit; [`ForcedExit::cancel`] stops it. Dropping it does not.
#[derive(Debug)]
pub struct ForcedExit {
    cancelled: Arc<(Mutex<bool>, Condvar)>,
}

impl ForcedExit {
    /// The exit will not happen (if it has not yet).
    pub fn cancel(&self) {
        let (flag, wake) = &*self.cancelled;
        *flag.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
    }
}

/// Calls `exit(1)` once `delay` has passed, from its own thread, unless cancelled first.
/// Production passes [`std::process::exit`].
///
/// # Panics
/// When the system cannot start a thread.
pub fn force_exit_after(delay: Duration, exit: impl FnOnce(i32) + Send + 'static) -> ForcedExit {
    let cancelled = Arc::new((Mutex::new(false), Condvar::new()));
    let waiting = Arc::clone(&cancelled);
    thread::Builder::new()
        .name("forced-exit".to_owned())
        .spawn(move || {
            let (flag, wake) = &*waiting;
            let guard = flag.lock().unwrap_or_else(PoisonError::into_inner);
            let (guard, _) = wake
                .wait_timeout_while(guard, delay, |cancelled| !*cancelled)
                .unwrap_or_else(PoisonError::into_inner);
            let cancelled = *guard;
            drop(guard);
            if !cancelled {
                exit(1);
            }
        })
        .expect("the forced exit's thread starts");
    ForcedExit { cancelled }
}
