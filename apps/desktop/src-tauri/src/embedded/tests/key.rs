//! The phone's master key (`master.key.wrapped`, wrapped by the Android Keystore through
//! [`KeyVault`]) and the per-launch token. The vaults here are fakes: an XOR "wrap" that a real
//! unwrap can tell from garbage, one that cannot unwrap, one that unwraps to the wrong length, and
//! one that cannot wrap.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::embedded::key::{KeyVault, MasterKey, master_key, new_token};

const KEY_FILE: &str = "master.key.wrapped";
const MARK: &[u8] = b"xor1";
const NOTE: &str = "# Kept\n\nThe learner's own words.\n";

/// Wraps by XOR behind a mark; unwraps only what it wrapped.
struct XorVault;

fn xor(bytes: &[u8]) -> Vec<u8> {
    bytes.iter().map(|byte| byte ^ 0x5a).collect()
}

impl KeyVault for XorVault {
    fn wrap(&self, key: &[u8]) -> Result<Vec<u8>, String> {
        Ok([MARK, &xor(key)].concat())
    }

    fn unwrap(&self, wrapped: &[u8]) -> Result<Vec<u8>, String> {
        wrapped
            .strip_prefix(MARK)
            .map(xor)
            .ok_or_else(|| "not wrapped by this vault".to_owned())
    }
}

/// The Keystore lost its key (the app was reinstalled, a backup restored elsewhere): it wraps,
/// but nothing it is given unwraps.
struct LostVault;

impl KeyVault for LostVault {
    fn wrap(&self, key: &[u8]) -> Result<Vec<u8>, String> {
        XorVault.wrap(key)
    }

    fn unwrap(&self, _wrapped: &[u8]) -> Result<Vec<u8>, String> {
        Err("javax.crypto.AEADBadTagException: Tag mismatch".to_owned())
    }
}

/// Unwraps to 16 bytes, whatever it is given.
struct ShortVault;

impl KeyVault for ShortVault {
    fn wrap(&self, key: &[u8]) -> Result<Vec<u8>, String> {
        XorVault.wrap(key)
    }

    fn unwrap(&self, _wrapped: &[u8]) -> Result<Vec<u8>, String> {
        Ok(vec![7; 16])
    }
}

/// The Keystore refuses to wrap.
struct BrokenVault;

impl KeyVault for BrokenVault {
    fn wrap(&self, _key: &[u8]) -> Result<Vec<u8>, String> {
        Err("android.security.KeyStoreException: no space".to_owned())
    }

    fn unwrap(&self, _wrapped: &[u8]) -> Result<Vec<u8>, String> {
        Err("no key".to_owned())
    }
}

/// The 32 bytes of a key as the api takes it (standard base64).
fn raw(key: &vt_api::secret::Secret) -> Vec<u8> {
    let bytes = STANDARD
        .decode(key.expose())
        .unwrap_or_else(|error| panic!("the key is standard base64: {error}"));
    assert_eq!(bytes.len(), 32, "a 32-byte key");
    bytes
}

/// The names in `dir`, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("lists the folder")
        .map(|entry| {
            entry
                .expect("reads an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after 1970")
        .as_secs()
}

/// A data folder with a key file `wrapped`, the database and its `-wal` and `-shm`, and a note.
fn data_dir_with_a_database(wrapped: &[u8]) -> tempfile::TempDir {
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    let dir = folder.path();
    fs::write(dir.join(KEY_FILE), wrapped).expect("the key file");
    fs::write(
        dir.join("voice-tutor.db"),
        b"SQLite format 3\0 the old rows",
    )
    .expect("the db");
    fs::write(dir.join("voice-tutor.db-wal"), b"the old wal").expect("the wal");
    fs::write(dir.join("voice-tutor.db-shm"), b"the old shm").expect("the shm");
    fs::create_dir_all(dir.join("notes")).expect("the notes folder");
    fs::write(dir.join("notes").join("kept.md"), NOTE).expect("a note");
    folder
}

/// `voice-tutor.db.unreadable-<secs>` with `secs` from `before` to now.
fn assert_stamped(moved: &Path, dir: &Path, before: u64) {
    assert_eq!(
        moved.parent(),
        Some(dir),
        "moved beside: {}",
        moved.display()
    );
    let name = moved
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_else(|| panic!("a UTF-8 name: {}", moved.display()));
    let secs: u64 = name
        .strip_prefix("voice-tutor.db.unreadable-")
        .and_then(|secs| secs.parse().ok())
        .unwrap_or_else(|| panic!("voice-tutor.db.unreadable-<unix seconds>: {name}"));
    assert!(
        (before..=now_secs()).contains(&secs),
        "stamped now: {secs} (from {before})"
    );
}

/// `master.key.wrapped.unreadable-<secs>` with `secs` from `before` to now; the stamp.
fn assert_key_stamp(kept: &Path, dir: &Path, before: u64) -> u64 {
    assert_eq!(kept.parent(), Some(dir), "kept beside: {}", kept.display());
    let name = kept
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_else(|| panic!("a UTF-8 name: {}", kept.display()));
    let secs: u64 = name
        .strip_prefix("master.key.wrapped.unreadable-")
        .and_then(|secs| secs.parse().ok())
        .unwrap_or_else(|| panic!("master.key.wrapped.unreadable-<unix seconds>: {name}"));
    assert!(
        (before..=now_secs()).contains(&secs),
        "stamped now: {secs} (from {before})"
    );
    secs
}

/// `path` with `suffix` appended to its name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[test]
fn a_missing_key_is_made_and_wrapped() {
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    let dir = folder.path();

    let made = master_key(dir, &XorVault).expect("a key");
    let MasterKey::New(key) = made else {
        panic!("a missing key file gives a new key");
    };
    let bytes = raw(&key);

    // Written wrapped, never as the key itself, and atomically (nothing left beside it).
    let written = fs::read(dir.join(KEY_FILE)).expect("the key file is written");
    assert_ne!(written, bytes, "the file holds the wrapped key");
    assert_eq!(XorVault.unwrap(&written), Ok(bytes.clone()));
    assert_eq!(entries(dir), [KEY_FILE]);

    let again = master_key(dir, &XorVault).expect("a key");
    let MasterKey::Opened(opened) = again else {
        panic!("the key file is opened the second time");
    };
    assert_eq!(opened, key, "the same key");
    assert_eq!(entries(dir), [KEY_FILE]);
}

#[test]
fn every_new_key_is_different() {
    let keys: BTreeSet<Vec<u8>> = (0..20)
        .map(|_| {
            let folder = tempfile::TempDir::new().expect("a temporary folder");
            let MasterKey::New(key) = master_key(folder.path(), &XorVault).expect("a key") else {
                panic!("a new key");
            };
            raw(&key)
        })
        .collect();

    assert_eq!(keys.len(), 20, "random keys");
}

#[test]
fn an_unreadable_key_moves_the_database_aside() {
    let folder = data_dir_with_a_database(b"wrapped by a Keystore key that is gone");
    let dir = folder.path();
    let before = now_secs();

    let MasterKey::Replaced { key, moved_aside } = master_key(dir, &LostVault).expect("a key")
    else {
        panic!("a key file that does not unwrap gives a replaced key");
    };
    let bytes = raw(&key);

    let moved = moved_aside.expect("the database was moved aside");
    assert_stamped(&moved, dir, before);
    assert_eq!(
        fs::read(&moved).expect("the old database is kept"),
        b"SQLite format 3\0 the old rows"
    );
    // Its -wal and -shm go with it: a stale -wal left behind would replay the old rows into the
    // new database.
    assert_eq!(
        fs::read(with_suffix(&moved, "-wal")).expect("the old wal is kept beside it"),
        b"the old wal"
    );
    assert_eq!(
        fs::read(with_suffix(&moved, "-shm")).expect("the old shm is kept beside it"),
        b"the old shm"
    );
    for gone in ["voice-tutor.db", "voice-tutor.db-wal", "voice-tutor.db-shm"] {
        assert!(!dir.join(gone).exists(), "{gone} is moved, not left");
    }

    // The notes are the learner's: untouched.
    assert_eq!(
        fs::read_to_string(dir.join("notes").join("kept.md")).expect("the note"),
        NOTE
    );

    // A new key file, wrapped, for the new key.
    let written = fs::read(dir.join(KEY_FILE)).expect("a new key file");
    assert_eq!(XorVault.unwrap(&written), Ok(bytes));
}

#[test]
fn an_unreadable_key_without_a_database_keeps_only_the_old_key_file() {
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    let dir = folder.path();
    fs::write(dir.join(KEY_FILE), b"garbage").expect("the key file");
    let before = now_secs();

    let MasterKey::Replaced { key, moved_aside } = master_key(dir, &LostVault).expect("a key")
    else {
        panic!("a key file that does not unwrap gives a replaced key");
    };

    assert_eq!(moved_aside, None, "no database: no database moved");
    let written = fs::read(dir.join(KEY_FILE)).expect("a new key file");
    assert_eq!(XorVault.unwrap(&written), Ok(raw(&key)));
    // The old key file is kept all the same: the Keystore may only have failed for a moment.
    let names = entries(dir);
    let [first, second] = names.as_slice() else {
        panic!("the new key file and the old one: {names:?}");
    };
    assert_eq!(first, KEY_FILE);
    let kept = dir.join(second);
    assert_key_stamp(&kept, dir, before);
    assert_eq!(fs::read(&kept).expect("the old key file"), b"garbage");
}

#[test]
fn a_key_of_the_wrong_length_counts_as_unreadable() {
    let folder = data_dir_with_a_database(b"xor1 anything");
    let dir = folder.path();
    let before = now_secs();

    let MasterKey::Replaced { key, moved_aside } = master_key(dir, &ShortVault).expect("a key")
    else {
        panic!("a 16-byte key gives a replaced key");
    };

    assert_eq!(raw(&key).len(), 32);
    let moved = moved_aside.expect("the database was moved aside");
    assert_stamped(&moved, dir, before);
    assert!(!dir.join("voice-tutor.db").exists());
    assert!(!dir.join("voice-tutor.db-wal").exists());
}

#[test]
fn a_vault_that_cannot_wrap_is_an_error_and_writes_nothing() {
    // A key that could not be saved wrapped would be lost at the next launch, and the database
    // with it: better no start than a start whose data cannot be read again.
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    let dir = folder.path();

    let made = master_key(dir, &BrokenVault);

    let Err(error) = made else {
        panic!("a key that cannot be wrapped is no key");
    };
    assert!(
        error.to_string().contains("no space"),
        "the vault's reason: {error}"
    );
    assert!(!dir.join(KEY_FILE).exists());
    assert_eq!(entries(dir), Vec::<String>::new());
}

#[test]
fn tokens_are_long_and_never_repeat() {
    let tokens: Vec<String> = (0..1000).map(|_| new_token().expose().to_owned()).collect();

    for token in &tokens {
        assert_eq!(
            token.len(),
            43,
            "32 bytes in base64url without padding: {token}"
        );
        assert!(
            token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
            "base64url only (safe in a query string): {token}"
        );
    }
    let distinct: BTreeSet<&String> = tokens.iter().collect();
    assert_eq!(distinct.len(), tokens.len(), "no token repeats");
}

#[test]
fn a_key_file_that_cannot_be_read_is_an_error_and_moves_nothing() {
    // Not "missing" (that makes a new key) and not "does not unwrap" (that replaces it): the
    // file is there but cannot be read, so nothing may be replaced or moved.
    let folder = data_dir_with_a_database(b"");
    let dir = folder.path();
    fs::remove_file(dir.join(KEY_FILE)).expect("removes the key file");
    fs::create_dir(dir.join(KEY_FILE)).expect("a folder where the key file should be");

    let opened = master_key(dir, &XorVault);

    assert!(
        opened.is_err(),
        "a key file that cannot be read is an error"
    );
    assert!(dir.join(KEY_FILE).is_dir(), "left as it was");
    assert_eq!(
        fs::read(dir.join("voice-tutor.db")).expect("the database is not moved"),
        b"SQLite format 3\0 the old rows"
    );
}

#[test]
fn a_key_that_cannot_be_written_is_an_error_and_leaves_nothing() {
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    // The data folder is missing (the manager makes it first; here nobody did).
    let dir = folder.path().join("missing");

    let made = master_key(&dir, &XorVault);

    assert!(made.is_err(), "a key that cannot be saved is no key");
    assert!(!dir.exists());
    assert_eq!(entries(folder.path()), Vec::<String>::new());
}

#[test]
fn a_database_that_cannot_be_moved_aside_keeps_the_old_key() {
    // Something is already where the database would go (a folder with the stamp the move would
    // use, for every second this test can run in): the move fails, so no new key may be written,
    // or the next start would open the old database with a key that is not its own.
    let folder = data_dir_with_a_database(b"wrapped by a Keystore key that is gone");
    let dir = folder.path();
    let now = now_secs();
    for secs in now.saturating_sub(1)..=now + 30 {
        let taken = dir.join(format!("voice-tutor.db.unreadable-{secs}"));
        fs::create_dir(&taken).expect("a folder in the way");
        fs::write(taken.join("keep"), "").expect("not empty");
    }

    let replaced = master_key(dir, &LostVault);

    assert!(replaced.is_err(), "the database could not be moved aside");
    assert_eq!(
        fs::read(dir.join(KEY_FILE)).expect("the old key file is kept"),
        b"wrapped by a Keystore key that is gone"
    );
    assert_eq!(
        fs::read(dir.join("voice-tutor.db")).expect("the database stays"),
        b"SQLite format 3\0 the old rows"
    );
}

#[test]
fn the_key_is_the_one_inside_any_master_key() {
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    let made = master_key(folder.path(), &XorVault).expect("a key");
    let MasterKey::New(key) = &made else {
        panic!("a new key");
    };
    let expected = key.clone();

    assert_eq!(made.into_key(), expected);
    let opened = master_key(folder.path(), &XorVault).expect("a key");
    assert_eq!(opened.into_key(), expected);
    let replaced = master_key(folder.path(), &LostVault).expect("a key");
    assert_ne!(replaced.into_key(), expected, "a replaced key is a new one");
}

#[test]
fn a_wal_that_cannot_be_moved_aside_is_an_error_and_keeps_the_old_key() {
    // The -wal must go with the database (a stale one would replay the old rows into the new
    // database): when it cannot, the start stops there, before a new key is written.
    let folder = data_dir_with_a_database(b"wrapped by a Keystore key that is gone");
    let dir = folder.path();
    let now = now_secs();
    for secs in now.saturating_sub(1)..=now + 30 {
        let taken = dir.join(format!("voice-tutor.db.unreadable-{secs}-wal"));
        fs::create_dir(&taken).expect("a folder in the way");
        fs::write(taken.join("keep"), "").expect("not empty");
    }

    let replaced = master_key(dir, &LostVault);

    assert!(replaced.is_err(), "the -wal could not be moved aside");
    assert_eq!(
        fs::read(dir.join(KEY_FILE)).expect("the old key file is kept"),
        b"wrapped by a Keystore key that is gone"
    );
    assert_eq!(
        fs::read(dir.join("voice-tutor.db-wal")).expect("the wal stays"),
        b"the old wal"
    );
}

const OLD_WRAPPED: &[u8] = b"wrapped by a Keystore key that is gone";

#[test]
fn a_replaced_key_keeps_the_old_key_file_with_the_databases_stamp() {
    let folder = data_dir_with_a_database(OLD_WRAPPED);
    let dir = folder.path();

    let MasterKey::Replaced { key, moved_aside } = master_key(dir, &LostVault).expect("a key")
    else {
        panic!("a key file that does not unwrap gives a replaced key");
    };

    let moved = moved_aside.expect("the database was moved aside");
    let stamp = moved
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("voice-tutor.db.unreadable-"))
        .unwrap_or_else(|| panic!("the database's stamp: {}", moved.display()))
        .to_owned();
    // The pair that opens together is easy to find: one stamp for both.
    let kept = dir.join(format!("{KEY_FILE}.unreadable-{stamp}"));
    assert_eq!(
        fs::read(&kept).expect("the old key file is kept beside the database"),
        OLD_WRAPPED,
        "the old wrapped bytes, intact"
    );
    let written = fs::read(dir.join(KEY_FILE)).expect("a new key file");
    assert_ne!(written, OLD_WRAPPED, "a new key file, not the old one");
    assert_eq!(XorVault.unwrap(&written), Ok(raw(&key)));
}

#[test]
fn a_keystore_that_failed_for_a_moment_leaves_the_old_pair_openable() {
    // A first launch with a working Keystore makes the key that seals the database.
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    let dir = folder.path();
    let MasterKey::New(first) = master_key(dir, &XorVault).expect("a key") else {
        panic!("a new key");
    };
    fs::write(
        dir.join("voice-tutor.db"),
        b"rows sealed with the first key",
    )
    .expect("the db");

    // The Keystore fails once: the key is replaced and the database moved aside.
    let MasterKey::Replaced { moved_aside, .. } = master_key(dir, &LostVault).expect("a key")
    else {
        panic!("a replaced key");
    };
    let moved = moved_aside.expect("the database was moved aside");

    // Both halves are still there: the old key file still unwraps to the database's key.
    let stamp = moved
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("voice-tutor.db.unreadable-"))
        .expect("the stamp")
        .to_owned();
    let kept = fs::read(dir.join(format!("{KEY_FILE}.unreadable-{stamp}")))
        .expect("the old key file is kept");
    assert_eq!(XorVault.unwrap(&kept), Ok(raw(&first)));
    assert_eq!(
        fs::read(&moved).expect("the old database"),
        b"rows sealed with the first key"
    );
}

#[test]
fn a_key_of_the_wrong_length_is_kept_too() {
    let folder = data_dir_with_a_database(b"xor1 short");
    let dir = folder.path();
    let before = now_secs();

    let MasterKey::Replaced { .. } = master_key(dir, &ShortVault).expect("a key") else {
        panic!("a 16-byte key gives a replaced key");
    };

    let kept: Vec<String> = entries(dir)
        .into_iter()
        .filter(|name| name.starts_with("master.key.wrapped.unreadable-"))
        .collect();
    let [kept] = kept.as_slice() else {
        panic!("one old key file kept: {kept:?}");
    };
    assert_key_stamp(&dir.join(kept), dir, before);
    assert_eq!(
        fs::read(dir.join(kept)).expect("the old key"),
        b"xor1 short"
    );
}
