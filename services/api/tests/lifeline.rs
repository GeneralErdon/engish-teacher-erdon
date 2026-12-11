//! The stdin lifeline (`vt_api::lifeline`), translated from `tests/unit/test_lifeline.py`: in local
//! mode the api stops when its stdin ends, which is how the desktop app asks it to stop, and how a
//! crashed app still stops it. If the graceful shutdown that follows hangs, a timer forces the
//! exit: the app that would have killed the api may have died with its own 15 s wait.
//!
//! Python's tests that replaced `sys.stdin` run here as a child: this test binary run again
//! ([`process_support::rerun`]), its real stdin the pipe, file or nothing the test gives it.
//!
//! What does not translate:
//! - The daemon flags of Python's threads and timer: a Rust thread never keeps the process alive.
//! - `test_watch_stdin_calls_back_on_a_closed_stream`: safe Rust cannot read a stream closed under
//!   its reader. A stream whose end already came stands for it (the end is met at once).
//! - `test_the_process_stdin_closes_while_the_watcher_waits` guarded against an abort of the Python
//!   interpreter (`_enter_buffered_busy`) Rust does not have. Its process form is
//!   `lifeline_process::exiting_while_the_lifeline_waits_is_a_clean_exit`.
//! - `os._exit` as the default `exit`: Rust's `force_exit_after` takes no default; `main` passes
//!   `std::process::exit`, which only the binary shows.
//! - A process without any stdin: Rust's runtime opens `/dev/null` on a closed descriptor 0 before
//!   `main`, so the closed stdin of these children reads as an immediate end.

mod process_support;

use std::fs::File;
use std::io::{self, Read, Write as _};
use std::process::Stdio;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use process_support::{KillOnDrop, child_role, record, rerun, steps, wait_for_step};
use tempfile::TempDir;
use vt_api::lifeline::{FORCE_EXIT_AFTER, force_exit_after, watch_stdin};

const WITHIN: Duration = Duration::from_secs(2);

/// How long a child may take to start and say it watches.
const CHILD_START: Duration = Duration::from_secs(10);

/// An `on_end` that reports its call on a channel. It is `FnOnce`: once is all it can be called,
/// and the channel disconnects when the watcher drops it.
fn on_end() -> (impl FnOnce() + Send + 'static, mpsc::Receiver<()>) {
    let (sender, receiver) = mpsc::channel();
    let on_end = move || {
        let _ = sender.send(());
    };
    (on_end, receiver)
}

/// `on_end` was called, once, and the watcher's thread then ended.
fn ended(watcher: JoinHandle<()>, ends: &mpsc::Receiver<()>) {
    assert!(
        !watcher_is_stuck(ends),
        "on_end was not called within {WITHIN:?}"
    );
    finished_once(watcher, ends);
}

/// Waits up to [`WITHIN`] for the call to `on_end`: true if it never came.
fn watcher_is_stuck(ends: &mpsc::Receiver<()>) -> bool {
    ends.recv_timeout(WITHIN).is_err()
}

/// After the call to `on_end` was received: the watcher's thread ends, and `on_end` is not
/// called again (it is dropped: the channel disconnects).
fn finished_once(watcher: JoinHandle<()>, ends: &mpsc::Receiver<()>) {
    let deadline = Instant::now() + WITHIN;
    while !watcher.is_finished() {
        assert!(
            Instant::now() < deadline,
            "the watcher still runs after on_end"
        );
        thread::sleep(Duration::from_millis(10));
    }
    watcher.join().expect("the watcher's thread does not panic");
    assert!(
        matches!(ends.try_recv(), Err(mpsc::TryRecvError::Disconnected)),
        "on_end was called once"
    );
}

/// The end has not come within `wait`.
fn not_ended(ends: &mpsc::Receiver<()>, wait: Duration) -> bool {
    matches!(ends.recv_timeout(wait), Err(RecvTimeoutError::Timeout))
}

#[test]
fn watch_stdin_calls_back_once_on_eof() {
    // The api's side of the pipe, and the parent's (the desktop app's).
    let (reader, mut writer) = io::pipe().expect("a pipe");
    let (on_end, ends) = on_end();

    let watcher = watch_stdin(Some(Box::new(reader)), on_end);

    assert!(!watcher.is_finished());
    // Whatever the parent writes is not an end; only end-of-file is. It is read, not left to
    // fill the pipe: more than a pipe holds goes through.
    writer.write_all(b"anything\n").expect("the parent writes");
    let (written, done) = mpsc::channel();
    let parent = thread::spawn(move || {
        let wrote = writer.write_all(&vec![b'x'; 1 << 20]);
        let _ = written.send(());
        wrote.map(|()| writer)
    });
    assert!(
        done.recv_timeout(WITHIN).is_ok(),
        "the watcher does not read what the parent writes"
    );
    let writer = parent
        .join()
        .expect("the parent's thread")
        .expect("the parent wrote");
    assert!(not_ended(&ends, Duration::from_millis(200)));

    drop(writer); // the parent closes its end (or dies): the reader gets end-of-file

    ended(watcher, &ends);
}

/// Makes the error a read fails with.
type MakeError = fn() -> io::Error;

/// A stream whose every read fails, as a closed or invalid stdin can.
struct Broken(MakeError);

impl Read for Broken {
    fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
        Err((self.0)())
    }
}

#[test]
fn watch_stdin_calls_back_on_a_read_error() {
    // A stdin that cannot be read can never deliver the end-of-file: stop now, rather than run on
    // with no way to be stopped. The error is handled in the thread, not raised there.
    let errors: [(&str, MakeError); 3] = [
        ("a bad descriptor", || io::Error::from_raw_os_error(9)),
        ("a closed file", || {
            io::Error::other("I/O operation on closed file")
        }),
        ("a broken pipe", || {
            io::Error::from(io::ErrorKind::BrokenPipe)
        }),
    ];
    for (case, error) in errors {
        let (on_end, ends) = on_end();

        let watcher = watch_stdin(Some(Box::new(Broken(error))), on_end);

        assert!(
            !watcher_is_stuck(&ends),
            "{case}: on_end was not called within {WITHIN:?}"
        );
        finished_once(watcher, &ends);
    }
}

#[test]
fn watch_stdin_calls_back_on_a_closed_stream() {
    // Safe Rust cannot close a stream under its reader: the parent closed its end before the
    // watcher began, so the end is there at the first read.
    let (reader, writer) = io::pipe().expect("a pipe");
    drop(writer);
    let (on_end, ends) = on_end();

    let watcher = watch_stdin(Some(Box::new(reader)), on_end);

    ended(watcher, &ends);
}

// ---------------------------------------------------------------- the process's own stdin

/// The child's part: watch this process's stdin (`None`), record `watching`, and `ended` when
/// `on_end` is called; exit 0 once the end came, 3 if it never did.
fn watch_the_process_stdin() -> ! {
    let (sender, receiver) = mpsc::channel();
    let _watcher = watch_stdin(None, move || {
        record("ended");
        let _ = sender.send(());
    });
    record("watching");
    let code = if receiver.recv_timeout(CHILD_START).is_ok() {
        0
    } else {
        3
    };
    std::process::exit(code)
}

/// The test `name` run again as a child that watches its stdin, `stdin` being what the test
/// gives it. Returns the child and its record file.
fn watching_child(name: &str, stdin: Stdio, folder: &TempDir) -> (KillOnDrop, std::path::PathBuf) {
    let record_file = folder.path().join("record.txt");
    let child = rerun(name, "watch", &record_file)
        .stdin(stdin)
        .spawn()
        .expect("the child starts");
    (KillOnDrop(child), record_file)
}

/// The child's status once it exits within `within`.
fn exit_code(child: &mut KillOnDrop, within: Duration) -> Option<i32> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(status) = child.0.try_wait().expect("the child's status") {
            return status.code();
        }
        assert!(
            Instant::now() < deadline,
            "the child still runs {within:?} on"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn watch_stdin_reads_the_process_stdin_by_default() {
    if child_role().is_some() {
        watch_the_process_stdin();
    }
    let folder = TempDir::new().expect("a temporary folder");
    let (mut child, record_file) = watching_child(
        "watch_stdin_reads_the_process_stdin_by_default",
        Stdio::piped(),
        &folder,
    );
    wait_for_step(&mut child.0, &record_file, "watching", CHILD_START);

    child
        .0
        .stdin
        .as_mut()
        .expect("a piped stdin")
        .write_all(b"anything\n")
        .expect("the parent writes");
    thread::sleep(Duration::from_millis(200));
    assert!(!steps(&record_file).contains(&"ended".to_owned()));
    drop(child.0.stdin.take()); // the parent closes its end

    assert_eq!(exit_code(&mut child, WITHIN * 2), Some(0));
    assert_eq!(steps(&record_file), ["watching", "ended"]);
}

/// A child run through `sh`, its descriptor 0 closed (`<&-`) before the test binary starts.
#[cfg(unix)]
fn without_stdin(name: &str, record_file: &std::path::Path) -> std::process::Command {
    let rerun = rerun(name, "watch", record_file);
    let mut command = std::process::Command::new("sh");
    command
        .arg("-c")
        .arg(r#"exec "$0" "$@" <&-"#)
        .arg(rerun.get_program())
        .args(rerun.get_args())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (variable, value) in rerun.get_envs() {
        if let Some(value) = value {
            command.env(variable, value);
        }
    }
    command
}

#[cfg(unix)]
#[test]
fn watch_stdin_calls_back_when_there_is_no_stdin() {
    // There is then no end-of-file to wait for: stop now, as for a read error. Running on would
    // leave the desktop app no graceful way to stop the api.
    if child_role().is_some() {
        watch_the_process_stdin();
    }
    let folder = TempDir::new().expect("a temporary folder");
    let record_file = folder.path().join("record.txt");
    let mut child = KillOnDrop(
        without_stdin(
            "watch_stdin_calls_back_when_there_is_no_stdin",
            &record_file,
        )
        .spawn()
        .expect("the child starts"),
    );

    assert_eq!(exit_code(&mut child, CHILD_START), Some(0));
    let steps = steps(&record_file);
    assert_eq!(
        steps.iter().filter(|step| *step == "ended").count(),
        1,
        "{steps:?}"
    );
}

#[test]
fn watch_stdin_calls_back_when_the_process_stdin_cannot_be_read() {
    // The process's own stdin on a descriptor that cannot be read (open for writing only), or
    // closed, can never deliver the end-of-file, as for a stream passed in: stop now.
    if child_role().is_some() {
        watch_the_process_stdin();
    }
    let name = "watch_stdin_calls_back_when_the_process_stdin_cannot_be_read";
    let folder = TempDir::new().expect("a temporary folder");
    let write_only = File::create(folder.path().join("stdin")).expect("a file to write");
    let (mut child, record_file) = watching_child(name, Stdio::from(write_only), &folder);

    assert_eq!(exit_code(&mut child, CHILD_START), Some(0), "write-only");
    assert_eq!(
        steps(&record_file)
            .iter()
            .filter(|step| *step == "ended")
            .count(),
        1,
        "write-only"
    );

    #[cfg(unix)]
    {
        let closed_record = folder.path().join("closed.txt");
        let mut closed = KillOnDrop(
            without_stdin(name, &closed_record)
                .spawn()
                .expect("the child starts"),
        );
        assert_eq!(exit_code(&mut closed, CHILD_START), Some(0), "closed");
        assert!(
            steps(&closed_record).contains(&"ended".to_owned()),
            "closed"
        );
    }
}

// ---------------------------------------------------------------- the forced exit

/// A short delay for the tests: the real one is [`FORCE_EXIT_AFTER`].
const FORCE: Duration = Duration::from_millis(300);

/// An `exit` that reports its status code on a channel, in place of `std::process::exit`.
fn exits() -> (impl FnOnce(i32) + Send + 'static, mpsc::Receiver<i32>) {
    let (sender, receiver) = mpsc::channel();
    let exit = move |code| {
        let _ = sender.send(code);
    };
    (exit, receiver)
}

#[test]
fn force_exit_after_exits_with_1_once_the_delay_has_passed() {
    let (exit, codes) = exits();
    let started = Instant::now();

    let forced = force_exit_after(FORCE, exit);

    assert!(
        matches!(
            codes.recv_timeout(FORCE / 3),
            Err(RecvTimeoutError::Timeout)
        ),
        "not before the delay"
    );
    let code = codes.recv_timeout(WITHIN).expect("exit was never called");
    assert!(
        started.elapsed() >= FORCE * 9 / 10,
        "{:?}",
        started.elapsed()
    );
    assert_eq!(code, 1, "not a clean exit");
    assert!(
        matches!(
            codes.recv_timeout(WITHIN),
            Err(RecvTimeoutError::Disconnected)
        ),
        "exit is called once, then dropped"
    );
    forced.cancel(); // too late: harmless
}

#[test]
fn a_cancelled_forced_exit_never_happens() {
    // A shutdown that ends in time cancels it.
    let (exit, codes) = exits();
    let forced = force_exit_after(FORCE, exit);

    forced.cancel();
    forced.cancel(); // twice is harmless

    assert!(
        codes.recv_timeout(FORCE * 2).is_err(),
        "a cancelled exit happened"
    );
}

#[test]
fn a_forced_exit_left_alone_still_happens() {
    // Python's timer ran whether or not its handle was kept: dropping the handle is not a
    // cancel, or a `main` that does not keep it would never be forced out.
    let (exit, codes) = exits();

    let _ = force_exit_after(FORCE, exit);

    assert_eq!(codes.recv_timeout(WITHIN), Ok(1));
}

#[test]
fn the_forced_exit_is_os_exit_after_twenty_seconds() {
    // Twenty seconds: after the 12 s graceful shutdown and the container's close
    // (`entrypoint::the_forced_exit_comes_after_the_graceful_shutdown` checks the order).
    assert_eq!(FORCE_EXIT_AFTER, Duration::from_secs(20));
}

/// A stream that is interrupted (`EINTR`) once, then reads from `then`.
struct InterruptedOnce<R> {
    interrupted: bool,
    then: R,
}

impl<R: Read> Read for InterruptedOnce<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !self.interrupted {
            self.interrupted = true;
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        self.then.read(buffer)
    }
}

#[test]
fn watch_stdin_retries_an_interrupted_read() {
    // A signal that interrupts the read is not the end: Python retried such reads (PEP 475),
    // and an api stopped by any signal would lose its lifeline.
    let (reader, writer) = io::pipe().expect("a pipe");
    let (on_end, ends) = on_end();
    let stream = InterruptedOnce {
        interrupted: false,
        then: reader,
    };

    let watcher = watch_stdin(Some(Box::new(stream)), on_end);

    assert!(not_ended(&ends, Duration::from_millis(300)));
    drop(writer);
    ended(watcher, &ends);
}
