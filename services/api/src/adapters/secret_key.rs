//! The master key that encrypts the database: 32 random bytes, never stored in the database.
//!
//! Where it comes from, in this order:
//!
//! 1. `VT_SECRET_KEY` (base64): servers, Docker secrets, or one key shared by several installs.
//! 2. An existing key file (`VT_SECRET_KEY_FILE`): created earlier where there was no keyring.
//! 3. The OS keyring (GNOME Keyring or `KWallet`, Windows Credential Manager): on a desktop,
//!    created on first start, so the key never touches the disk in the clear.
//! 4. A new key file, mode 0600: containers and headless machines have no keyring.
//!
//! Losing the key loses what the database holds (saved API keys): it cannot be recovered.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::path::Path;

use base64::Engine;
use base64::alphabet::STANDARD;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use rand::Rng;
use vt_contracts::validate::python_strip;

pub const KEY_BYTES: usize = 32;
pub const KEYRING_SERVICE: &str = "voice-tutor";
pub const KEYRING_USERNAME: &str = "master-key";

/// The OS keyring failed: locked, access denied, or its service broke.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct KeyringError(pub String);

/// The part of an OS keyring used here. Blocking.
pub trait Keyring: Send + Sync {
    /// The stored password, or `None` when there is no such entry.
    ///
    /// # Errors
    /// The keyring failed (which is not "no entry").
    fn get_password(&self, service: &str, username: &str) -> Result<Option<String>, KeyringError>;

    /// Stores `password`, replacing any.
    ///
    /// # Errors
    /// The keyring failed.
    fn set_password(
        &self,
        service: &str,
        username: &str,
        password: &str,
    ) -> Result<(), KeyringError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Environment,
    File,
    Keyring,
}

/// The master key and where it came from.
#[derive(Clone, PartialEq, Eq)]
pub struct MasterKey {
    pub value: [u8; 32],
    pub source: KeySource,
    /// The variable, file or keyring entry it came from (never the key itself).
    pub location: String,
}

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MasterKey")
            .field("value", &"**********")
            .field("source", &self.source)
            .field("location", &self.location)
            .finish()
    }
}

/// The configured key is unusable; the message says how to fix it.
#[derive(Debug, thiserror::Error)]
pub enum SecretKeyError {
    /// Not 32 bytes in base64. `location` is `VT_SECRET_KEY`, the file or the keyring entry.
    #[error("{location} must be 32 random bytes in base64. Create one with: vt-api generate-key")]
    Malformed { location: String },
    /// The keyring exists but failed: never a reason to make a new key, since the database was
    /// encrypted with the one it holds.
    #[error("the OS keyring failed ({location}): {error}")]
    Keyring {
        location: String,
        error: KeyringError,
    },
    /// The key file cannot be read or created.
    #[error("{path}: {error}")]
    File { path: String, error: std::io::Error },
}

/// Base64 as Python's `b64decode(validate=True)` reads it: the standard alphabet, padding
/// required and exact, and unused trailing bits allowed.
const PYTHON_BASE64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
);

const ENVIRONMENT: &str = "VT_SECRET_KEY";

/// A new key, base64: what `VT_SECRET_KEY` expects.
#[must_use]
pub fn generate() -> String {
    let mut key = [0; KEY_BYTES];
    rand::rng().fill_bytes(&mut key);
    PYTHON_BASE64.encode(key)
}

/// Finds the key, or creates one. Blocking (files, D-Bus): run it on a blocking thread.
///
/// # Errors
/// A malformed key, a failing keyring, or a key file that cannot be read or created.
pub fn load_master_key(
    environment: Option<&str>,
    key_file: &Path,
    keyring: Option<&dyn Keyring>,
) -> Result<MasterKey, SecretKeyError> {
    // An empty variable is unset, as Python's `if environment:` has it.
    if let Some(encoded) = environment.filter(|encoded| !encoded.is_empty()) {
        return Ok(MasterKey {
            value: decode(encoded, ENVIRONMENT)?,
            source: KeySource::Environment,
            location: ENVIRONMENT.to_owned(),
        });
    }
    let path = key_file.display().to_string();
    // A key file that may be there but cannot be checked (a folder without access) is an error,
    // never a reason to make a new key.
    match key_file.try_exists() {
        Ok(true) => return from_file(key_file, path),
        Ok(false) => {}
        Err(error) => return Err(SecretKeyError::File { path, error }),
    }
    if let Some(keyring) = keyring {
        return from_keyring(keyring);
    }
    new_file(key_file, path)
}

fn decode(encoded: &str, location: &str) -> Result<[u8; KEY_BYTES], SecretKeyError> {
    let malformed = || SecretKeyError::Malformed {
        location: location.to_owned(),
    };
    let bytes = PYTHON_BASE64
        .decode(python_strip(encoded))
        .map_err(|_| malformed())?;
    <[u8; KEY_BYTES]>::try_from(bytes.as_slice()).map_err(|_| malformed())
}

fn from_file(key_file: &Path, path: String) -> Result<MasterKey, SecretKeyError> {
    let bytes = match fs::read(key_file) {
        Ok(bytes) => bytes,
        Err(error) => return Err(SecretKeyError::File { path, error }),
    };
    // The file is ASCII: anything else is not a key (Python stops on it with a traceback).
    let value = match String::from_utf8(bytes) {
        Ok(text) if text.is_ascii() => decode(&text, &path)?,
        _ => return Err(SecretKeyError::Malformed { location: path }),
    };
    Ok(MasterKey {
        value,
        source: KeySource::File,
        location: path,
    })
}

fn from_keyring(keyring: &dyn Keyring) -> Result<MasterKey, SecretKeyError> {
    let location = format!("keyring: service {KEYRING_SERVICE}, user {KEYRING_USERNAME}");
    let failed = |error| SecretKeyError::Keyring {
        location: location.clone(),
        error,
    };
    // A keyring that exists but fails (locked, denied) is an error, never a reason to fall back
    // to a new key: the database was encrypted with the one in the keyring.
    let found = keyring
        .get_password(KEYRING_SERVICE, KEYRING_USERNAME)
        .map_err(failed)?;
    let stored = if let Some(stored) = found {
        stored
    } else {
        let fresh = generate();
        keyring
            .set_password(KEYRING_SERVICE, KEYRING_USERNAME, &fresh)
            .map_err(failed)?;
        fresh
    };
    Ok(MasterKey {
        value: decode(&stored, &location)?,
        source: KeySource::Keyring,
        location,
    })
}

/// A new key file: missing folders made private (0700), the file created only if absent and
/// private (0600) from its first byte, and flushed to disk before the key is used.
fn new_file(key_file: &Path, path: String) -> Result<MasterKey, SecretKeyError> {
    if let Some(folder) = key_file
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
    {
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        if let Err(error) = builder.create(folder) {
            return Err(SecretKeyError::File {
                path: folder.display().to_string(),
                error,
            });
        }
    }
    let encoded = generate();
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(key_file).and_then(|mut file| {
        file.write_all(format!("{encoded}\n").as_bytes())?;
        file.sync_all()
    });
    if let Err(error) = written {
        return Err(SecretKeyError::File { path, error });
    }
    Ok(MasterKey {
        value: decode(&encoded, &path)?,
        source: KeySource::File,
        location: path,
    })
}
