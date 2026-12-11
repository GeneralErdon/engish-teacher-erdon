//! The users' home folders, as Python's `expanduser` finds them.
//!
//! - Unix: `~` is `$HOME`; without it, Python asked `getpwuid(getuid())`. With no libc, the uid
//!   is the owner of the process's own `/proc/self`, looked up in `/etc/passwd`; where either is
//!   missing there is no home (ruling). `~name` is looked up in `/etc/passwd`, which misses users
//!   only NSS knows (LDAP, SSSD, systemd-homed; ruling).
//! - Windows: `USERPROFILE`, else `HOMEDRIVE` + `HOMEPATH`; another user's home is guessed beside
//!   the current one's, when that one is named after the current user (`ntpath`).

use std::path::PathBuf;

use crate::ports::notebook::Homes;

/// The operating system's homes.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsHomes;

/// `userhome.rstrip('/') or '/'`, byte for byte.
#[cfg(unix)]
fn trimmed(home: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt as _;
    let end = home
        .iter()
        .rposition(|byte| *byte != b'/')
        .map_or(0, |at| at + 1);
    let home = if end == 0 { b"/" } else { &home[..end] };
    PathBuf::from(std::ffi::OsStr::from_bytes(home))
}

/// The home of the first `/etc/passwd` entry whose field `at` (0: the name, 2: the uid) is
/// `wanted`, the file read as bytes (a Latin-1 comment field must not hide every entry).
#[cfg(unix)]
fn passwd_home(at: usize, wanted: &[u8]) -> Option<PathBuf> {
    let text = std::fs::read("/etc/passwd").ok()?;
    text.split(|byte| *byte == b'\n')
        .filter(|line| !line.starts_with(b"#"))
        .map(|line| line.split(|byte| *byte == b':').collect::<Vec<_>>())
        .find(|fields| fields.len() >= 7 && fields[at] == wanted)
        .map(|fields| trimmed(fields[5]))
}

#[cfg(unix)]
impl Homes for OsHomes {
    fn home(&self) -> Option<PathBuf> {
        if let Some(home) = std::env::var_os("HOME") {
            use std::os::unix::ffi::OsStrExt as _;
            return Some(trimmed(home.as_bytes()));
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::os::unix::fs::MetadataExt as _;
            let uid = std::fs::metadata("/proc/self").ok()?.uid();
            passwd_home(2, uid.to_string().as_bytes())
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        None
    }

    fn user_home(&self, name: &str) -> Option<PathBuf> {
        passwd_home(0, name.as_bytes())
    }
}

#[cfg(windows)]
impl Homes for OsHomes {
    fn home(&self) -> Option<PathBuf> {
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            return Some(PathBuf::from(profile));
        }
        let path = std::env::var_os("HOMEPATH")?;
        let mut home = PathBuf::from(std::env::var_os("HOMEDRIVE").unwrap_or_default());
        home.push(path);
        Some(home)
    }

    fn user_home(&self, name: &str) -> Option<PathBuf> {
        let home = self.home()?;
        let current = std::env::var_os("USERNAME");
        if current.as_deref() == Some(std::ffi::OsStr::new(name)) {
            return Some(home);
        }
        // Profiles sit side by side, named after their users: a guess that holds only when the
        // current one is named after the current user.
        let (folder, last) = split(&home.to_string_lossy());
        if current.as_deref() != Some(std::ffi::OsStr::new(&last)) {
            return None;
        }
        Some(PathBuf::from(folder).join(name))
    }
}

/// `ntpath.split`: the folder (its separators trimmed, the root kept) and the last name, which
/// is empty after a trailing separator.
#[cfg(windows)]
fn split(path: &str) -> (String, String) {
    let is_separator = |c: char| c == '\\' || c == '/';
    // The drive or UNC share, which `split` never cuts.
    let drive = if path.as_bytes().get(1) == Some(&b':') {
        2
    } else if path.starts_with(r"\\") || path.starts_with("//") {
        let rest = &path[2..];
        let server = rest.find(is_separator).map_or(rest.len(), |at| at + 1);
        let share = rest[server..]
            .find(is_separator)
            .unwrap_or(rest.len() - server);
        2 + server + share
    } else {
        0
    };
    let (root, rest) = path.split_at(drive.min(path.len()));
    let cut = rest.rfind(is_separator).map_or(0, |at| at + 1);
    let (head, tail) = rest.split_at(cut);
    let trimmed = head.trim_end_matches(is_separator);
    let head = if trimmed.is_empty() { head } else { trimmed };
    (format!("{root}{head}"), tail.to_owned())
}
