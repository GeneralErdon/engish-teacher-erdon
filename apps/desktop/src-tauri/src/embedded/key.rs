//! The phone's master key and the per-launch token.
//!
//! The master key seals the saved provider keys in the settings database. On the phone it lives
//! in `master.key.wrapped`, encrypted by the Android Keystore ([`KeyVault`]), whose own key never
//! leaves the phone. When that file can no longer be opened (data restored to another phone, a
//! reset Keystore), the database it sealed is unreadable: it is moved aside, with its `-wal` and
//! `-shm`, and a new key starts a fresh one. The learner's notes are files, untouched.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::rand::{SecureRandom as _, SystemRandom};
use vt_api::secret::Secret;

use crate::backend::DATABASE;

/// The wrapped master key, in the data folder.
const KEY_FILE: &str = "master.key.wrapped";
const KEY_BYTES: usize = 32;
/// What goes with the database when it is moved aside: SQLite's write-ahead log holds its latest
/// commits, and a stale one left behind would be replayed into the new database.
const COMPANIONS: [&str; 2] = ["-wal", "-shm"];

/// Encrypts and decrypts the master key with a key the platform keeps (the Android Keystore).
/// The error is the platform's reason, as text.
pub trait KeyVault: Send + Sync {
    /// # Errors
    /// The platform refused.
    fn wrap(&self, key: &[u8]) -> Result<Vec<u8>, String>;
    /// # Errors
    /// The platform could not decrypt `wrapped` (another phone's, or its key is gone).
    fn unwrap(&self, wrapped: &[u8]) -> Result<Vec<u8>, String>;
}

/// The master key for this start, as the api takes it (standard base64 of 32 bytes).
#[derive(Debug)]
pub enum MasterKey {
    /// The saved key, opened.
    Opened(Secret),
    /// There was none: a new one, now saved.
    New(Secret),
    /// The saved one could not be opened: a new one, now saved, and the database it sealed moved
    /// to `moved_aside` (`None` when there was no database).
    Replaced {
        key: Secret,
        moved_aside: Option<PathBuf>,
    },
}

impl MasterKey {
    #[must_use]
    pub fn into_key(self) -> Secret {
        match self {
            Self::Opened(key) | Self::New(key) | Self::Replaced { key, .. } => key,
        }
    }
}

/// The master key in `data_dir` (which must exist), made and saved when there is none, replaced
/// when it cannot be opened.
///
/// # Errors
/// The key file or the database cannot be read, moved or written, or `vault` cannot wrap a new
/// key (then nothing is written: a key that could not be saved would be lost at the next start,
/// and the data sealed with it).
pub fn master_key(data_dir: &Path, vault: &dyn KeyVault) -> io::Result<MasterKey> {
    let file = data_dir.join(KEY_FILE);
    let wrapped = match fs::read(&file) {
        Ok(wrapped) => wrapped,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(MasterKey::New(save_new_key(&file, vault)?));
        }
        Err(error) => return Err(error),
    };
    match vault.unwrap(&wrapped) {
        Ok(key) if key.len() == KEY_BYTES => {
            Ok(MasterKey::Opened(Secret::new(STANDARD.encode(key))))
        }
        // Undecryptable, or not a key: either way the database it sealed cannot be read.
        Ok(_) | Err(_) => {
            let (key, wrapped) = new_key(vault)?;
            let moved_aside = move_database_aside(data_dir)?;
            write_atomically(&file, &wrapped)?;
            Ok(MasterKey::Replaced { key, moved_aside })
        }
    }
}

/// A new token for one start: 32 random bytes, base64url without padding (43 characters, safe in
/// a query string).
///
/// # Panics
/// If the system has no randomness to give, as nothing else would be safe then.
#[must_use]
pub fn new_token() -> Secret {
    Secret::new(URL_SAFE_NO_PAD.encode(random_bytes()))
}

fn random_bytes() -> [u8; KEY_BYTES] {
    let mut bytes = [0; KEY_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system's random generator works");
    bytes
}

/// A new key, and its wrapped form.
fn new_key(vault: &dyn KeyVault) -> io::Result<(Secret, Vec<u8>)> {
    let key = random_bytes();
    let wrapped = vault.wrap(&key).map_err(|reason| {
        io::Error::other(format!("the Keystore could not wrap a new key: {reason}"))
    })?;
    Ok((Secret::new(STANDARD.encode(key)), wrapped))
}

fn save_new_key(file: &Path, vault: &dyn KeyVault) -> io::Result<Secret> {
    let (key, wrapped) = new_key(vault)?;
    write_atomically(file, &wrapped)?;
    Ok(key)
}

/// Writes beside, then renames: a crash never leaves half a key file.
fn write_atomically(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut temp = file.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    let written = fs::write(&temp, bytes).and_then(|()| fs::rename(&temp, file));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// Renames the database and its companions to `voice-tutor.db.unreadable-<unix seconds>`
/// (`-wal`, `-shm` after it); the database's new path, if there was one.
fn move_database_aside(data_dir: &Path) -> io::Result<Option<PathBuf>> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let aside = data_dir.join(format!("{DATABASE}.unreadable-{stamp}"));
    let moved = move_if_there(&data_dir.join(DATABASE), &aside)?;
    for suffix in COMPANIONS {
        move_if_there(
            &data_dir.join(format!("{DATABASE}{suffix}")),
            &with_suffix(&aside, suffix),
        )?;
    }
    Ok(moved.then_some(aside))
}

/// Whether `from` was there to move.
fn move_if_there(from: &Path, to: &Path) -> io::Result<bool> {
    match fs::rename(from, to) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
#[path = "tests/key.rs"]
mod tests;
