//! `vt_api::adapters::secret_key` finds the master key as the Python api does
//! (`services/api/src/vt_api/adapters/secret_key.py`): `VT_SECRET_KEY`, else an existing key
//! file, else the OS keyring, else a new key file.
//!
//! The first tests translate `tests/unit/test_secret_key.py` and keep its names. Its two tests of
//! `usable_keyring` are left out: they check the Python `keyring` package's backend priorities,
//! and the Rust `os_keyring` reaches the real OS keyring, so it is not unit-tested. The keyrings
//! here are fakes in memory.
//!
//! How each text is read as base64 comes from `tests/golden/sealed.json` (`master_keys`,
//! `key_files`), recorded from Python's `load_master_key` by `tests/golden/record_sealed.py`,
//! through all three channels: `VT_SECRET_KEY`, the keyring and the key file. Where Python
//! crashes on text that is not ASCII, Rust reports a malformed key.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use serde_json::Value;
use tempfile::TempDir;
use vt_api::adapters::secret_key::{
    KEY_BYTES, KEYRING_SERVICE, KEYRING_USERNAME, KeySource, Keyring, KeyringError, MasterKey,
    SecretKeyError, generate, load_master_key,
};

const GOLDEN: &str = include_str!("golden/sealed.json");

/// The key of the Python tests: `bytes(range(32))`.
const KEY: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31,
];
/// `base64.b64encode(KEY)`.
const ENCODED: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const KEYRING_LOCATION: &str = "keyring: service voice-tutor, user master-key";
/// Python's message after the location, with the Rust command.
const MALFORMED: &str = " must be 32 random bytes in base64. Create one with: vt-api generate-key";
const FAILURE: &str = "the keyring is locked";
/// A keyring nobody asked.
const NO_CALLS: [&str; 0] = [];

fn golden() -> Value {
    serde_json::from_str(GOLDEN).expect("tests/golden/sealed.json is JSON")
}

fn cases<'a>(golden: &'a Value, section: &str) -> &'a [Value] {
    golden[section]
        .as_array()
        .unwrap_or_else(|| panic!("sealed.json has no {section}"))
}

fn string<'a>(case: &'a Value, field: &str) -> &'a str {
    case[field]
        .as_str()
        .unwrap_or_else(|| panic!("{field} is not a string in {case}"))
}

fn unhex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "odd hex {text:?}");
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02x}").expect("writing to a String");
        text
    })
}

/// Standard base64 with padding: Python's `base64.b64encode`.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let mut group = [0; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = (u32::from(group[0]) << 16) | (u32::from(group[1]) << 8) | u32::from(group[2]);
        for sextet in 0..4 {
            if sextet <= chunk.len() {
                let index = (bits >> (18 - 6 * sextet)) & 0x3f;
                text.push(char::from(ALPHABET[index as usize]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

fn text(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 path")
}

fn folder() -> TempDir {
    TempDir::new().expect("a temporary folder")
}

fn entry() -> (String, String) {
    (KEYRING_SERVICE.to_owned(), KEYRING_USERNAME.to_owned())
}

/// A keyring in memory, which notes the calls it gets.
#[derive(Default)]
struct MemoryKeyring {
    entries: Mutex<BTreeMap<(String, String), String>>,
    calls: Mutex<Vec<&'static str>>,
}

impl MemoryKeyring {
    /// A keyring holding `password` in the api's entry.
    fn holding(password: &str) -> Self {
        let keyring = Self::default();
        keyring
            .entries
            .lock()
            .expect("an unpoisoned lock")
            .insert(entry(), password.to_owned());
        keyring
    }

    fn entries(&self) -> BTreeMap<(String, String), String> {
        self.entries.lock().expect("an unpoisoned lock").clone()
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().expect("an unpoisoned lock").clone()
    }
}

impl Keyring for MemoryKeyring {
    fn get_password(&self, service: &str, username: &str) -> Result<Option<String>, KeyringError> {
        self.calls.lock().expect("an unpoisoned lock").push("get");
        let key = (service.to_owned(), username.to_owned());
        Ok(self.entries().get(&key).cloned())
    }

    fn set_password(
        &self,
        service: &str,
        username: &str,
        password: &str,
    ) -> Result<(), KeyringError> {
        self.calls.lock().expect("an unpoisoned lock").push("set");
        self.entries.lock().expect("an unpoisoned lock").insert(
            (service.to_owned(), username.to_owned()),
            password.to_owned(),
        );
        Ok(())
    }
}

/// A keyring that fails: on `get_password`, or (holding nothing) on `set_password`.
struct FailingKeyring {
    on_get: bool,
    calls: Mutex<Vec<&'static str>>,
}

impl FailingKeyring {
    fn new(on_get: bool) -> Self {
        Self {
            on_get,
            calls: Mutex::default(),
        }
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().expect("an unpoisoned lock").clone()
    }
}

impl Keyring for FailingKeyring {
    fn get_password(&self, _: &str, _: &str) -> Result<Option<String>, KeyringError> {
        self.calls.lock().expect("an unpoisoned lock").push("get");
        if self.on_get {
            Err(KeyringError(FAILURE.to_owned()))
        } else {
            Ok(None)
        }
    }

    fn set_password(&self, _: &str, _: &str, _: &str) -> Result<(), KeyringError> {
        self.calls.lock().expect("an unpoisoned lock").push("set");
        Err(KeyringError(FAILURE.to_owned()))
    }
}

fn loaded(environment: Option<&str>, key_file: &Path, keyring: Option<&dyn Keyring>) -> MasterKey {
    load_master_key(environment, key_file, keyring).unwrap_or_else(|error| {
        panic!(
            "no key from {environment:?}, {}: {error}",
            key_file.display()
        )
    })
}

/// The location a malformed key names; panics on anything else.
fn malformed_location(result: Result<MasterKey, SecretKeyError>) -> String {
    match result {
        Err(SecretKeyError::Malformed { location }) => location,
        other => panic!("expected a malformed key, got {other:?}"),
    }
}

/// A `File` error naming `path`, in its field and its message.
fn assert_file_error(result: Result<MasterKey, SecretKeyError>, path: &Path) {
    let error = result.expect_err("an unusable key file");
    let message = error.to_string();
    match error {
        SecretKeyError::File { path: named, .. } => assert_eq!(named, text(path)),
        other => panic!(
            "expected an error reading {}, got {other:?}",
            path.display()
        ),
    }
    assert!(message.contains(text(path)), "{message}");
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set the mode");
}

/// A folder's mode for the length of a test, given back (even on a panic) so that the
/// temporary folder can be removed.
#[cfg(unix)]
struct FolderMode<'a> {
    path: &'a Path,
    restore: u32,
}

#[cfg(unix)]
impl<'a> FolderMode<'a> {
    fn set(path: &'a Path, mode: u32) -> Self {
        let restore = self::mode(path);
        set_mode(path, mode);
        Self { path, restore }
    }
}

#[cfg(unix)]
impl Drop for FolderMode<'_> {
    fn drop(&mut self) {
        set_mode(self.path, self.restore);
    }
}

#[test]
fn the_environment_wins() {
    let folder = folder();
    let key_file = folder.path().join("secret.key");
    fs::write(&key_file, generate()).expect("write the key file");
    let keyring = MemoryKeyring::default();

    let key = loaded(Some(&format!("  {ENCODED}\n")), &key_file, Some(&keyring));

    assert_eq!(
        (key.value, key.source, key.location.as_str()),
        (KEY, KeySource::Environment, "VT_SECRET_KEY")
    );
    assert!(!format!("{key:?}").contains(ENCODED));
    assert_eq!(keyring.calls(), NO_CALLS);
}

#[test]
fn a_bad_key_says_how_to_make_one() {
    // The second is `base64.b64encode(b"short")`.
    for bad in ["not base64!", "c2hvcnQ="] {
        let folder = folder();
        let key_file = folder.path().join("k");

        let error = load_master_key(Some(bad), &key_file, None).expect_err(bad);

        let message = error.to_string();
        assert!(
            message.contains("VT_SECRET_KEY must be 32 random bytes"),
            "{message}"
        );
        assert!(message.contains("vt-api generate-key"), "{message}");
        assert_eq!(message, format!("VT_SECRET_KEY{MALFORMED}"));
        assert_eq!(malformed_location(Err(error)), "VT_SECRET_KEY");
        assert!(!key_file.exists());
    }
}

#[test]
fn an_existing_key_file_wins_over_the_keyring() {
    let folder = folder();
    let path = folder.path().join("secret.key");
    fs::write(&path, format!("{ENCODED}\n")).expect("write the key file");
    let keyring = MemoryKeyring::default();

    let key = loaded(None, &path, Some(&keyring));

    assert_eq!(
        (key.value, key.source, key.location.as_str()),
        (KEY, KeySource::File, text(&path))
    );
    assert!(keyring.entries().is_empty());
    assert_eq!(keyring.calls(), NO_CALLS);
}

#[test]
fn a_damaged_key_file_is_reported() {
    let folder = folder();
    let path = folder.path().join("secret.key");
    fs::write(&path, "garbage").expect("write the key file");

    let error = load_master_key(None, &path, None).expect_err("garbage");

    assert!(error.to_string().contains(text(&path)), "{error}");
    assert_eq!(error.to_string(), format!("{}{MALFORMED}", text(&path)));
    assert_eq!(malformed_location(Err(error)), text(&path));
    // Never replaced by a new key.
    assert_eq!(fs::read_to_string(&path).expect("the key file"), "garbage");
}

#[test]
fn the_keyring_keeps_a_new_key() {
    let folder = folder();
    let key_file = folder.path().join("secret.key");
    let keyring = MemoryKeyring::default();

    let first = loaded(None, &key_file, Some(&keyring));
    let again = loaded(None, &key_file, Some(&keyring));

    assert_eq!(first.source, KeySource::Keyring);
    assert_eq!(first.location, KEYRING_LOCATION);
    assert_eq!(first.value, again.value);
    assert_eq!(
        keyring.entries(),
        BTreeMap::from([(entry(), base64(&first.value))])
    );
    assert_eq!(keyring.calls(), ["get", "set", "get"]); // read back, never replaced
    assert!(!key_file.exists()); // nothing on disk
    // The Python api's entry: either api finds the key the other made.
    assert_eq!(
        (KEYRING_SERVICE, KEYRING_USERNAME),
        ("voice-tutor", "master-key")
    );
}

#[test]
fn without_a_keyring_a_private_key_file_is_created() {
    let folder = folder();
    let path = folder.path().join("private").join("secret.key");

    let first = loaded(None, &path, None);
    let again = loaded(None, &path, None);

    assert_eq!(first.source, KeySource::File);
    assert_eq!(first.value, again.value);
    #[cfg(unix)]
    {
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().expect("a folder")), 0o700);
    }
}

/// Created with `O_EXCL` and mode 0600 from the first byte; every missing folder is made 0700.
/// A key file that exists is only read, and a link at the path is never followed.
#[cfg(unix)]
#[test]
fn a_new_key_file_is_mode_0600_and_never_overwritten() {
    let folder = folder();
    let missing = folder.path().join("José Pérez");
    let path = missing.join("voice tutor").join("secret.key");

    let key = loaded(None, &path, None);

    assert_eq!(
        (key.source, key.location.as_str()),
        (KeySource::File, text(&path))
    );
    let written = fs::read_to_string(&path).expect("the key file");
    assert_eq!(written, format!("{}\n", base64(&key.value)));
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().expect("a folder")), 0o700);
    assert_eq!(mode(&missing), 0o700, "a missing folder above it");

    // The next start reads it.
    let again = loaded(None, &path, None);
    assert_eq!(again.value, key.value);
    assert_eq!(fs::read_to_string(&path).expect("the key file"), written);

    // A key file that exists is read, never replaced.
    let existing = folder.path().join("existing.key");
    fs::write(&existing, format!("{ENCODED}\n")).expect("write the key file");
    let read = loaded(None, &existing, None);
    assert_eq!((read.value, read.source), (KEY, KeySource::File));
    assert_eq!(
        fs::read_to_string(&existing).expect("the key file"),
        format!("{ENCODED}\n")
    );

    // A link to nowhere looks like no file, but the new key never goes where it points.
    let target = folder.path().join("target.key");
    let link = folder.path().join("link.key");
    std::os::unix::fs::symlink(&target, &link).expect("a link");
    assert_file_error(load_master_key(None, &link, None), &link);
    assert!(!target.exists());
}

/// Python's `mkdir(exist_ok=True)`: a folder that exists (a volume, say) keeps its mode.
#[cfg(unix)]
#[test]
fn an_existing_folder_keeps_its_mode() {
    let folder = folder();
    let shared = folder.path().join("data");
    fs::create_dir(&shared).expect("a folder");
    set_mode(&shared, 0o755);
    let path = shared.join("secret.key");

    loaded(None, &path, None);

    assert_eq!(mode(&shared), 0o755);
    assert_eq!(mode(&path), 0o600);
}

/// A keyring that exists but fails is never a reason to make a new key: the database was
/// encrypted with the one it holds. Nothing is written anywhere.
#[test]
fn a_failing_keyring_is_an_error_not_a_new_key() {
    // Failing to read, then (on first start) failing to store the new key.
    for (on_get, calls) in [(true, vec!["get"]), (false, vec!["get", "set"])] {
        let folder = folder();
        let key_file = folder.path().join("private").join("secret.key");
        let keyring = FailingKeyring::new(on_get);

        let error = load_master_key(None, &key_file, Some(&keyring)).expect_err("a failure");

        let message = error.to_string();
        match error {
            SecretKeyError::Keyring { location, error } => {
                assert_eq!(location, KEYRING_LOCATION);
                assert_eq!(error, KeyringError(FAILURE.to_owned()));
            }
            other => panic!("expected a keyring error, got {other:?}"),
        }
        assert!(message.contains(KEYRING_LOCATION), "{message}");
        assert!(message.contains(FAILURE), "{message}");
        assert_eq!(
            message,
            format!("the OS keyring failed ({KEYRING_LOCATION}): {FAILURE}")
        );
        assert_eq!(keyring.calls(), calls);
        assert!(
            !key_file.parent().expect("a folder").exists(),
            "nothing on disk"
        );
    }

    // Never asked while the environment or a key file holds the key.
    let folder = folder();
    let key_file = folder.path().join("secret.key");
    let keyring = FailingKeyring::new(true);
    let key = loaded(Some(ENCODED), &key_file, Some(&keyring));
    assert_eq!((key.value, key.source), (KEY, KeySource::Environment));
    fs::write(&key_file, format!("{ENCODED}\n")).expect("write the key file");
    let key = loaded(None, &key_file, Some(&keyring));
    assert_eq!((key.value, key.source), (KEY, KeySource::File));
    assert_eq!(keyring.calls(), NO_CALLS);
}

#[test]
fn the_debug_output_never_shows_the_key() {
    let key = MasterKey {
        value: KEY,
        source: KeySource::File,
        location: "/data/secret.key".to_owned(),
    };

    for shown in [format!("{key:?}"), format!("{key:#?}")] {
        assert!(shown.contains("**********"), "{shown}");
        assert!(shown.contains("/data/secret.key"), "{shown}");
        assert!(shown.contains("File"), "{shown}");
        for part in ["AAEC", "000102", "0, 1", "29", "30", "31"] {
            assert!(!shown.contains(part), "{part:?} in {shown}");
        }
    }

    let folder = folder();
    let absent = folder.path().join("secret.key");
    let from_environment = loaded(Some(ENCODED), &absent, None);
    let shown = format!("{from_environment:?}");
    assert!(
        !shown.contains("AAEC") && !shown.contains("0, 1"),
        "{shown}"
    );

    // Nor does a malformed key's error show the text given (here, the key's first 31 bytes).
    let near = base64(&KEY[..31]);
    let error = load_master_key(Some(&near), &absent, None).expect_err("31 bytes");
    for shown in [format!("{error}"), format!("{error:?}")] {
        assert!(!shown.contains("AAEC"), "{shown}");
    }
}

fn source_name(source: KeySource) -> &'static str {
    match source {
        KeySource::Environment => "environment",
        KeySource::File => "file",
        KeySource::Keyring => "keyring",
    }
}

/// `result` against Python's outcome: the source and the key, or an error. Python's
/// `SecretKeyError` and its crashes on text that is not ASCII (`ValueError`,
/// `UnicodeDecodeError`) are all a malformed key naming `location`, the channel's.
fn check(
    recorded: &Value,
    result: Result<MasterKey, SecretKeyError>,
    location: &str,
    key_file: &Path,
    what: &str,
) {
    if let Some(error) = recorded.get("error") {
        match result {
            Err(SecretKeyError::Malformed { location: named }) => {
                assert_eq!(named, location, "{what}");
            }
            other => panic!("{what}: Python raised {error}, Rust gave {other:?}"),
        }
        return;
    }
    let key = result.unwrap_or_else(|error| panic!("{what}: Python read a key, Rust: {error}"));
    assert_eq!(
        source_name(key.source),
        string(recorded, "source"),
        "{what}"
    );
    let expected_location = match key.source {
        KeySource::Environment => "VT_SECRET_KEY",
        KeySource::Keyring => KEYRING_LOCATION,
        KeySource::File => text(key_file),
    };
    assert_eq!(key.location, expected_location, "{what}");
    if let Some(value) = recorded.get("value_hex") {
        let value = value.as_str().expect("hex");
        assert_eq!(hex(&key.value), value, "{what}");
    }
}

/// `content` as the key file, with an empty keyring at hand that must stay unused.
fn check_key_file(recorded: &Value, content: &[u8], what: &str) {
    let folder = folder();
    let path = folder.path().join("secret.key");
    fs::write(&path, content).expect("write the key file");
    let keyring = MemoryKeyring::default();

    let result = load_master_key(None, &path, Some(&keyring));

    check(recorded, result, text(&path), &path, what);
    assert_eq!(keyring.calls(), NO_CALLS, "{what}: the keyring was asked");
    assert_eq!(
        fs::read(&path).expect("the key file"),
        content,
        "{what}: replaced"
    );
}

/// Python's `base64.b64decode(text.strip(), validate=True)` and its 32-byte check, read from
/// `VT_SECRET_KEY`, from the keyring and from the key file.
#[test]
fn reads_base64_as_python_does() {
    let golden = golden();

    for case in cases(&golden, "master_keys") {
        let (name, given) = (string(case, "name"), string(case, "text"));
        let folder = folder();
        let absent = folder.path().join("absent").join("secret.key");

        // VT_SECRET_KEY, with an empty keyring at hand.
        let keyring = MemoryKeyring::default();
        let result = load_master_key(Some(given), &absent, Some(&keyring));
        let what = format!("{name}: VT_SECRET_KEY");
        check(
            &case["environment"],
            result,
            "VT_SECRET_KEY",
            &absent,
            &what,
        );
        let asked = if given.is_empty() {
            vec!["get", "set"] // unset: the keyring makes the key
        } else {
            vec![]
        };
        assert_eq!(keyring.calls(), asked, "{what}");

        // The keyring's stored value: read, never replaced.
        let keyring = MemoryKeyring::holding(given);
        let result = load_master_key(None, &absent, Some(&keyring));
        let what = format!("{name}: the keyring");
        check(&case["keyring"], result, KEYRING_LOCATION, &absent, &what);
        assert_eq!(keyring.calls(), ["get"], "{what}");
        assert_eq!(
            keyring.entries(),
            BTreeMap::from([(entry(), given.to_owned())]),
            "{what}"
        );
        assert!(!absent.parent().expect("a folder").exists(), "{what}");

        // The key file, in UTF-8.
        check_key_file(
            &case["file"],
            given.as_bytes(),
            &format!("{name}: the key file"),
        );
    }
}

/// Python reads the key file as ASCII and crashes on anything else (`UnicodeDecodeError`); here
/// it is a malformed key. The texts of `master_keys` with characters beyond ASCII are checked
/// as key files too, by `reads_base64_as_python_does`.
#[test]
fn a_key_file_that_is_not_ascii_is_malformed() {
    let golden = golden();

    for case in cases(&golden, "key_files") {
        let name = string(case, "name");
        assert!(
            case["file"].get("error").is_some(),
            "{name}: Python read it"
        );

        check_key_file(&case["file"], &unhex(string(case, "bytes_hex")), name);
    }
}

/// Python's `if environment:`: an empty `VT_SECRET_KEY` is unset; spaces alone are a bad key.
#[test]
fn an_empty_environment_is_unset() {
    let in_keyring = base64(&[0x22; 32]);
    let folder = folder();
    let key_file = folder.path().join("secret.key");

    // No key file, no keyring: a new key file.
    let key = loaded(Some(""), &key_file, None);
    assert_eq!(
        (key.source, key.location.as_str()),
        (KeySource::File, text(&key_file))
    );
    assert!(key_file.exists());

    // The key file that now exists.
    let keyring = MemoryKeyring::holding(&in_keyring);
    let again = loaded(Some(""), &key_file, Some(&keyring));
    assert_eq!((again.value, again.source), (key.value, KeySource::File));
    assert_eq!(keyring.calls(), NO_CALLS);

    // No key file: the keyring.
    let absent = folder.path().join("absent.key");
    let key = loaded(Some(""), &absent, Some(&keyring));
    assert_eq!((key.value, key.source), ([0x22; 32], KeySource::Keyring));
    assert!(!absent.exists());

    for blank in [" ", "   ", "\n", "\t\r\n"] {
        let result = load_master_key(Some(blank), &absent, Some(&keyring));
        assert_eq!(malformed_location(result), "VT_SECRET_KEY", "{blank:?}");
    }
}

#[test]
fn the_order_is_environment_key_file_keyring_new_key_file() {
    let (in_file, in_keyring) = ([0x11; 32], [0x22; 32]);
    let folder = folder();
    let key_file = folder.path().join("secret.key");
    fs::write(&key_file, format!("{}\n", base64(&in_file))).expect("write the key file");
    let keyring = MemoryKeyring::holding(&base64(&in_keyring));

    // 1. VT_SECRET_KEY, over all the others.
    let key = loaded(Some(ENCODED), &key_file, Some(&keyring));
    assert_eq!(
        (key.value, key.source, key.location.as_str()),
        (KEY, KeySource::Environment, "VT_SECRET_KEY")
    );
    assert_eq!(keyring.calls(), NO_CALLS);

    // 2. The key file that exists, over the keyring.
    let key = loaded(None, &key_file, Some(&keyring));
    assert_eq!(
        (key.value, key.source, key.location.as_str()),
        (in_file, KeySource::File, text(&key_file))
    );
    assert_eq!(keyring.calls(), NO_CALLS);

    // 3. The keyring, when there is no key file; none is made.
    fs::remove_file(&key_file).expect("remove the key file");
    let key = loaded(None, &key_file, Some(&keyring));
    assert_eq!(
        (key.value, key.source, key.location.as_str()),
        (in_keyring, KeySource::Keyring, KEYRING_LOCATION)
    );
    assert_eq!(keyring.calls(), ["get"]);
    assert!(!key_file.exists());

    // 4. A new key file, without a keyring.
    let key = loaded(None, &key_file, None);
    assert_eq!(
        (key.source, key.location.as_str()),
        (KeySource::File, text(&key_file))
    );
    assert_ne!(key.value, in_file);
    assert_ne!(key.value, in_keyring);
    assert_eq!(
        fs::read_to_string(&key_file).expect("the key file"),
        format!("{}\n", base64(&key.value))
    );
}

#[test]
fn a_malformed_keyring_value_is_reported() {
    let folder = folder();
    let key_file = folder.path().join("secret.key");
    let keyring = MemoryKeyring::holding("garbage");

    let error = load_master_key(None, &key_file, Some(&keyring)).expect_err("garbage");

    assert_eq!(error.to_string(), format!("{KEYRING_LOCATION}{MALFORMED}"));
    assert_eq!(malformed_location(Err(error)), KEYRING_LOCATION);
    // Neither replaced nor worked around.
    assert_eq!(
        keyring.entries(),
        BTreeMap::from([(entry(), "garbage".to_owned())])
    );
    assert_eq!(keyring.calls(), ["get"]);
    assert!(!key_file.exists());
}

#[test]
fn generate_gives_a_new_base64_key_each_time() {
    assert_eq!(base64(&KEY), ENCODED, "this file's encoder");
    assert_eq!(KEY_BYTES, 32);
    let folder = folder();
    let absent = folder.path().join("secret.key");

    let keys: Vec<String> = (0..16).map(|_| generate()).collect();

    for encoded in &keys {
        assert_eq!(encoded.len(), 44, "{encoded:?}");
        let key = loaded(Some(encoded), &absent, None);
        // The canonical base64 of 32 bytes: what Python's `generate` gives.
        assert_eq!(&base64(&key.value), encoded);
    }
    assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), keys.len());
}

/// A key file that exists but cannot be read is an error naming it, never a reason to ask the
/// keyring or make a new key.
#[test]
fn an_unreadable_key_file_is_a_file_error() {
    let folder = folder();
    let keyring = MemoryKeyring::holding(ENCODED);

    // A folder where the key file should be.
    let path = folder.path().join("secret.key");
    fs::create_dir(&path).expect("a folder");
    assert_file_error(load_master_key(None, &path, Some(&keyring)), &path);
    assert_eq!(keyring.calls(), NO_CALLS);

    // A file nobody may read (but root, who reads anything: then there is nothing to check).
    #[cfg(unix)]
    {
        let locked = folder.path().join("locked.key");
        fs::write(&locked, format!("{ENCODED}\n")).expect("write the key file");
        set_mode(&locked, 0o000);
        if fs::read(&locked).is_err() {
            assert_file_error(load_master_key(None, &locked, Some(&keyring)), &locked);
            assert_eq!(keyring.calls(), NO_CALLS);
        }
    }
}

#[test]
fn a_key_file_whose_folder_cannot_be_made_is_a_file_error() {
    let folder = folder();
    let blocker = folder.path().join("a-file");
    fs::write(&blocker, "").expect("write a file");
    let key_file = blocker.join("secret.key");

    match load_master_key(None, &key_file, None) {
        Err(SecretKeyError::File { path, .. }) => {
            assert!(
                path == text(&key_file) || path == text(&blocker),
                "the error names {path}"
            );
        }
        other => panic!("expected an error making {key_file:?}, got {other:?}"),
    }
}

/// A key file that may be there but cannot be checked (its folder cannot be searched) is an
/// error naming it: never the keyring, which would make a new key, nor a new file. Python's
/// `exists()` says False there and goes on to the keyring (the ruling differs on purpose).
/// Root searches any folder: then there is nothing to check.
#[cfg(unix)]
#[test]
fn a_key_file_that_cannot_be_checked_is_a_file_error() {
    let folder = folder();

    for holds_a_key in [true, false] {
        let shut = folder
            .path()
            .join(if holds_a_key { "with a key" } else { "empty" });
        fs::create_dir(&shut).expect("a folder");
        let key_file = shut.join("secret.key");
        if holds_a_key {
            fs::write(&key_file, format!("{ENCODED}\n")).expect("write the key file");
        }
        let keyring = MemoryKeyring::default();

        {
            let _searchable_again = FolderMode::set(&shut, 0o600); // read and write, no search
            if key_file.try_exists().is_ok() {
                return;
            }

            assert_file_error(load_master_key(None, &key_file, Some(&keyring)), &key_file);
            assert_file_error(load_master_key(None, &key_file, None), &key_file);
        }

        assert_eq!(keyring.calls(), NO_CALLS, "holds a key: {holds_a_key}");
        assert!(keyring.entries().is_empty());
        assert_eq!(key_file.exists(), holds_a_key, "nothing made");
        if holds_a_key {
            assert_eq!(
                fs::read_to_string(&key_file).expect("the key file"),
                format!("{ENCODED}\n"),
                "nothing replaced"
            );
        }
    }
}

/// A key file under a file (`ENOTDIR`) cannot be checked either: an error naming it, with the
/// keyring left alone. Python's `exists()` says False and would use the keyring.
#[cfg(unix)]
#[test]
fn a_key_file_under_a_file_is_a_file_error() {
    let folder = folder();
    let blocker = folder.path().join("a-file");
    fs::write(&blocker, "").expect("write a file");
    let key_file = blocker.join("secret.key");
    let keyring = MemoryKeyring::default();

    assert_file_error(load_master_key(None, &key_file, Some(&keyring)), &key_file);

    assert_eq!(keyring.calls(), NO_CALLS);
    assert_eq!(fs::read(&blocker).expect("the file"), b"");
}

/// A missing folder that cannot be made is an error naming that folder; a key file that cannot
/// be made in a folder that exists, one naming the key file. Root writes anywhere: skipped.
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_made_is_a_file_error_naming_it() {
    let folder = folder();
    let read_only = folder.path().join("read-only");
    fs::create_dir(&read_only).expect("a folder");
    let _writable_again = FolderMode::set(&read_only, 0o500);
    if fs::create_dir(read_only.join("probe")).is_ok() {
        return;
    }

    let missing = read_only.join("missing");
    assert_file_error(
        load_master_key(None, &missing.join("secret.key"), None),
        &missing,
    );
    assert!(!missing.exists());

    let key_file = read_only.join("secret.key");
    assert_file_error(load_master_key(None, &key_file, None), &key_file);
    assert!(!key_file.exists());
}

/// Python reads through a link; the location is the path as given, not where it points.
#[cfg(unix)]
#[test]
fn a_key_file_behind_a_link_is_read() {
    let folder = folder();
    let target = folder.path().join("real.key");
    fs::write(&target, format!("{ENCODED}\n")).expect("write the key file");
    let link = folder.path().join("secret.key");
    std::os::unix::fs::symlink(&target, &link).expect("a link");
    let keyring = MemoryKeyring::default();

    let key = loaded(None, &link, Some(&keyring));

    assert_eq!(
        (key.value, key.source, key.location.as_str()),
        (KEY, KeySource::File, text(&link))
    );
    assert_eq!(keyring.calls(), NO_CALLS);
}

/// The api loads the key on a blocking thread: the key and its errors cross threads.
#[test]
fn the_key_loads_on_another_thread() {
    fn send_and_sync<T: Send + Sync>() {}
    send_and_sync::<MasterKey>();
    send_and_sync::<SecretKeyError>();
    send_and_sync::<MemoryKeyring>();
    let folder = folder();
    let key_file = folder.path().join("secret.key");
    let keyring = std::sync::Arc::new(MemoryKeyring::holding(ENCODED));

    let loaded = std::thread::spawn({
        let keyring = std::sync::Arc::clone(&keyring);
        move || load_master_key(None, &key_file, Some(keyring.as_ref()))
    })
    .join()
    .expect("the thread finished");

    let key = loaded.unwrap_or_else(|error| panic!("{error}"));
    assert_eq!((key.value, key.source), (KEY, KeySource::Keyring));
}
