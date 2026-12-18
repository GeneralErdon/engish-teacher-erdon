//! An engine that dies with the api: on Linux, `PR_SET_PDEATHSIG` = `SIGKILL`, set between fork
//! and exec. Elsewhere a no-op (Windows uses a kill-on-close job; nix offers `prctl` on Linux
//! only).
#![cfg_attr(target_os = "linux", allow(unsafe_code))]

use std::io;

use process_wrap::tokio::{CommandWrap, CommandWrapper};
use tokio::process::Command;

/// A process-wrap wrapper: the child gets `SIGKILL` when the thread that forked it ends, so it
/// must be forked by a thread that lives as long as the api.
#[derive(Debug, Default, Clone, Copy)]
pub struct DieWithParent {
    parent: Option<u32>,
}

impl DieWithParent {
    /// For the race test: a parent pid that has already gone.
    #[doc(hidden)]
    #[must_use]
    pub fn for_parent(pid: u32) -> Self {
        Self { parent: Some(pid) }
    }
}

impl CommandWrapper for DieWithParent {
    #[cfg(target_os = "linux")]
    fn pre_spawn(&mut self, command: &mut Command, _core: &CommandWrap) -> io::Result<()> {
        use nix::sys::prctl::set_pdeathsig;
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::{Pid, getpid, getppid};

        let parent = match self.parent {
            Some(pid) => Pid::from_raw(
                i32::try_from(pid).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
            ),
            None => getpid(),
        };
        // SAFETY: the closure runs in the forked child before exec. It makes only
        // async-signal-safe system calls (prctl, getppid, getpid, kill) through nix, allocates
        // nothing and takes no lock.
        unsafe {
            command.pre_exec(move || {
                set_pdeathsig(Signal::SIGKILL)?;
                if getppid() != parent {
                    // The api died before the line above: nothing will signal this child.
                    kill(getpid(), Signal::SIGKILL)?;
                }
                Ok(())
            });
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn pre_spawn(&mut self, _command: &mut Command, _core: &CommandWrap) -> io::Result<()> {
        let _ = self.parent;
        Ok(())
    }
}
