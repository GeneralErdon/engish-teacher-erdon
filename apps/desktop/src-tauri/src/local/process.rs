//! The api as a child process that never outlives the app (spec: "The process tree").
//!
//! - Windows: a job object with kill-on-close (process-wrap's `JobObject` with `KillOnDrop`),
//!   and no console window. A crash of the app closes the job, which ends the api and the
//!   engines it started.
//! - Linux: its own process group, killed as a whole after the grace period.
//! - Both: the api's stdin is a pipe the app holds. Closing it asks the api to stop gracefully
//!   (the api's stdin lifeline), and a crash of the app closes it too.
//!
//! Needs a real process tree, so it is checked by the real-engine suite and the manual checklist,
//! not by unit tests (excluded from coverage, as `shell.rs` is).

use std::fs::{self, OpenOptions};
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use tokio::process::ChildStdin;

use crate::local::command::{ApiCommand, foreign_variables};

/// A running api.
pub struct Api {
    child: Box<dyn ChildWrapper>,
    /// The lifeline: dropping it closes the api's stdin.
    stdin: Option<ChildStdin>,
}

/// Starts the api with `environment` added, its output appended to `log_file`.
pub fn spawn(
    command: &ApiCommand,
    environment: &[(String, String)],
    log_file: &Path,
) -> io::Result<Api> {
    if let Some(folder) = log_file.parent() {
        fs::create_dir_all(folder)?;
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file)?;
    let errors = log.try_clone()?;
    let foreign =
        foreign_variables(std::env::vars_os().filter_map(|(name, _)| name.into_string().ok()));
    let mut wrapped = CommandWrap::with_new(&command.program, |cmd| {
        for name in &foreign {
            cmd.env_remove(name);
        }
        cmd.args(&command.args)
            .envs(environment.iter().map(|(name, value)| (name, value)))
            .current_dir(&command.current_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(errors));
    });
    #[cfg(windows)]
    {
        use process_wrap::tokio::{CreationFlags, JobObject};
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        wrapped
            .wrap(CreationFlags(CREATE_NO_WINDOW))
            .wrap(JobObject);
    }
    #[cfg(unix)]
    wrapped.wrap(process_wrap::tokio::ProcessGroup::leader());
    wrapped.wrap(KillOnDrop);
    let mut child = wrapped.spawn()?;
    let stdin = child.stdin().take();
    Ok(Api { child, stdin })
}

impl Api {
    /// Its exit status once it has exited on its own.
    pub fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// Asks it to stop (closes its stdin), gives it `grace` to write the open conversation's
    /// note and stop its engines, then ends whatever is left of its tree.
    pub async fn stop(mut self, grace: Duration) {
        drop(self.stdin.take());
        let exited = tokio::time::timeout(grace, self.child.wait()).await;
        if !matches!(exited, Ok(Ok(_))) {
            let _ = self.child.start_kill();
            let _ = self.child.wait().await;
        }
    }
}
