//! `vt_api::adapters::secret_box` seals secret columns exactly as the Python api does
//! (`services/api/src/vt_api/adapters/secret_box.py`), so a database moves between the two.
//!
//! The first tests translate `tests/unit/test_secret_box.py` and keep its names. The rest compare
//! with `tests/golden/sealed.json`, recorded from the Python api by
//! `tests/golden/record_sealed.py`: the keys `derive_key` gives, values Python sealed (Rust must
//! open them), and values Python refuses to open, with the error it raises.
//!
//! The values Rust seals open in Rust with the keys Python derived, and keep the layout; the
//! ignored `rust_sealed_values_open_in_python` hands them to Python as well.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use vt_api::adapters::secret_box::{SecretBox, SecretBoxError, derive_key};

const GOLDEN: &str = include_str!("golden/sealed.json");

/// The master key of the Python tests: `bytes(range(32))`.
const MASTER: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31,
];

const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
/// `0x01 | nonce | tag`: the length of an empty plaintext's value, and the shortest one.
const OVERHEAD: usize = 1 + NONCE_BYTES + TAG_BYTES;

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

fn bytes_of(case: &Value, field: &str) -> Vec<u8> {
    unhex(string(case, field))
}

fn key_of(case: &Value, field: &str) -> [u8; 32] {
    bytes_of(case, field)
        .try_into()
        .unwrap_or_else(|bytes: Vec<u8>| panic!("{field} has {} bytes, not 32", bytes.len()))
}

fn columns_box(master: &[u8; 32]) -> SecretBox {
    SecretBox::new(derive_key(master, "columns"))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// The key Python derived from this master for `"columns"`.
fn python_columns_key(golden: &Value, master: &[u8; 32]) -> [u8; 32] {
    let master = hex(master);
    let case = cases(golden, "derived")
        .iter()
        .find(|case| string(case, "master_hex") == master && string(case, "purpose") == "columns")
        .unwrap_or_else(|| panic!("sealed.json derives no columns key from {master}"));
    key_of(case, "derived_hex")
}

#[test]
fn keys_are_derived_per_purpose() {
    // Python also checks that both are 32 bytes long: the type says so here.
    let (sqlcipher, columns) = (
        derive_key(&MASTER, "sqlcipher"),
        derive_key(&MASTER, "columns"),
    );

    assert_ne!(sqlcipher, columns);
    assert_ne!(columns, MASTER);
    assert_ne!(sqlcipher, MASTER);
    assert_eq!(derive_key(&MASTER, "columns"), columns);
}

#[test]
fn seal_and_open() {
    let secrets = columns_box(&MASTER);

    let sealed = secrets.seal("sk-fake-1234", "row 1");

    assert_eq!(
        secrets.open(&sealed, "row 1"),
        Ok("sk-fake-1234".to_owned())
    );
    assert!(!contains(&sealed, b"sk-fake"));
    assert_ne!(secrets.seal("sk-fake-1234", "row 1"), sealed); // a fresh nonce every time
}

fn flip_last_byte(sealed: &[u8]) -> Vec<u8> {
    let mut damaged = sealed.to_vec();
    *damaged.last_mut().expect("a sealed value is not empty") ^= 1;
    damaged
}

fn same(sealed: &[u8]) -> Vec<u8> {
    sealed.to_vec()
}

fn unknown_version(sealed: &[u8]) -> Vec<u8> {
    [&[2], &sealed[1..]].concat()
}

fn truncated(sealed: &[u8]) -> Vec<u8> {
    sealed[..20].to_vec()
}

#[test]
fn anything_else_does_not_open() {
    type Tamper = fn(&[u8]) -> Vec<u8>;
    // (Python's id, tamper, context, master, the error)
    let cases: [(&str, Tamper, &str, [u8; 32], SecretBoxError); 5] = [
        (
            "moved to another row",
            same,
            "row 2",
            MASTER,
            SecretBoxError::CannotOpen,
        ),
        (
            "another key",
            same,
            "row 1",
            [0; 32],
            SecretBoxError::CannotOpen,
        ),
        (
            "damaged",
            flip_last_byte,
            "row 1",
            MASTER,
            SecretBoxError::CannotOpen,
        ),
        (
            "unknown version",
            unknown_version,
            "row 1",
            MASTER,
            SecretBoxError::NotSealed,
        ),
        (
            "truncated",
            truncated,
            "row 1",
            MASTER,
            SecretBoxError::NotSealed,
        ),
    ];

    for (name, tamper, context, master, error) in cases {
        let sealed = columns_box(&MASTER).seal("sk-fake-1234", "row 1");

        assert_eq!(
            columns_box(&master).open(&tamper(&sealed), context),
            Err(error),
            "{name}"
        );
    }
}

/// HKDF-SHA256 without a salt and with the info `voice-tutor/<purpose>` (UTF-8), as Python's.
#[test]
fn derives_the_keys_python_derives() {
    let golden = golden();

    for case in cases(&golden, "derived") {
        let (master, purpose) = (key_of(case, "master_hex"), string(case, "purpose"));

        assert_eq!(
            hex(&derive_key(&master, purpose)),
            string(case, "derived_hex"),
            "master {}, purpose {purpose:?}",
            hex(&master)
        );
    }
}

#[test]
fn opens_a_value_python_sealed() {
    let golden = golden();

    for case in cases(&golden, "sealed") {
        let name = string(case, "name");
        let master = key_of(case, "master_hex");
        let (plaintext, context) = (string(case, "plaintext"), string(case, "context"));
        let sealed = bytes_of(case, "sealed_hex");
        let secrets = columns_box(&master);

        assert_eq!(
            secrets.open(&sealed, context),
            Ok(plaintext.to_owned()),
            "{name}"
        );

        // Another context: the row's identity is authenticated.
        for other in [
            format!("{context} "),
            format!("{context}\0"),
            "row 2".to_owned(),
        ] {
            assert_eq!(
                secrets.open(&sealed, &other),
                Err(SecretBoxError::CannotOpen),
                "{name}: opened with the context {other:?}"
            );
        }
        // Another key: another purpose's, another master's, or the master itself.
        for (what, key) in [
            ("the sqlcipher key", derive_key(&master, "sqlcipher")),
            ("another master's", derive_key(&[0x5a; 32], "columns")),
            ("the master itself", master),
        ] {
            assert_eq!(
                SecretBox::new(key).open(&sealed, context),
                Err(SecretBoxError::CannotOpen),
                "{name}: opened with {what}"
            );
        }
        // A flipped bit anywhere after the version: the nonce, the ciphertext or the tag.
        let length = sealed.len();
        let places: BTreeSet<usize> = [
            1,
            NONCE_BYTES,
            NONCE_BYTES + 1,
            length - TAG_BYTES - 1,
            length - TAG_BYTES,
            length - 1,
        ]
        .into();
        for at in places {
            let mut damaged = sealed.clone();
            damaged[at] ^= 0x01;
            assert_eq!(
                secrets.open(&damaged, context),
                Err(SecretBoxError::CannotOpen),
                "{name}: byte {at} flipped"
            );
        }
        // A truncated tag: too short to be sealed, or a tag that no longer matches.
        for cut in [1, TAG_BYTES] {
            let shorter = &sealed[..length - cut];
            let error = if shorter.len() < OVERHEAD {
                SecretBoxError::NotSealed
            } else {
                SecretBoxError::CannotOpen
            };
            assert_eq!(
                secrets.open(shorter, context),
                Err(error),
                "{name}: {cut} bytes cut"
            );
        }
    }
}

/// Every value Python refuses, Rust refuses with the same error: its message is Python's. A
/// plaintext that is not UTF-8 crashes Python (`UnicodeDecodeError`); Rust cannot open it.
#[test]
fn refuses_what_python_refuses() {
    let golden = golden();

    for case in cases(&golden, "refused") {
        let name = string(case, "name");
        let secrets = SecretBox::new(derive_key(
            &key_of(case, "master_hex"),
            string(case, "purpose"),
        ));
        let expected = match string(case, "error") {
            "not a sealed value" => SecretBoxError::NotSealed,
            "wrong key or context, or damaged data" | "UnicodeDecodeError" => {
                SecretBoxError::CannotOpen
            }
            other => panic!("{name}: an unknown error {other:?}"),
        };

        let result = secrets.open(&bytes_of(case, "sealed_hex"), string(case, "context"));

        assert_eq!(result, Err(expected), "{name}");
        if string(case, "error") != "UnicodeDecodeError" {
            assert_eq!(expected.to_string(), string(case, "error"), "{name}");
        }
    }
}

#[test]
fn every_seal_has_a_fresh_nonce() {
    let (first, second) = (columns_box(&MASTER), columns_box(&MASTER));

    // Two boxes of the same key, as two requests or two runs of the api would hold.
    let sealed: Vec<Vec<u8>> = (0..32)
        .flat_map(|_| {
            [
                first.seal("sk-fake-1234", "row 1"),
                second.seal("sk-fake-1234", "row 1"),
            ]
        })
        .collect();

    let nonces: BTreeSet<&[u8]> = sealed.iter().map(|value| &value[1..=NONCE_BYTES]).collect();
    assert_eq!(nonces.len(), sealed.len(), "a nonce was used twice");
    assert!(!nonces.contains(&[0; NONCE_BYTES][..]), "an all-zero nonce");
    for value in &sealed {
        assert_eq!(first.open(value, "row 1"), Ok("sk-fake-1234".to_owned()));
    }
}

/// `0x01 | nonce (12) | ciphertext (as long as the UTF-8 plaintext) | tag (16)`, as Python's
/// values (their lengths agree), and Rust's values open with the key Python derived.
#[test]
fn a_value_rust_seals_opens_with_the_key_python_derived() {
    let golden = golden();

    for case in cases(&golden, "sealed") {
        let name = string(case, "name");
        let master = key_of(case, "master_hex");
        let (plaintext, context) = (string(case, "plaintext"), string(case, "context"));

        let sealed = columns_box(&master).seal(plaintext, context);

        assert_eq!(sealed[0], 1, "{name}: the version");
        assert_eq!(
            sealed.len(),
            OVERHEAD + plaintext.len(),
            "{name}: the length"
        );
        assert_eq!(
            sealed.len(),
            bytes_of(case, "sealed_hex").len(),
            "{name}: Python's length"
        );
        if plaintext.len() >= 4 {
            assert!(
                !contains(&sealed, plaintext.as_bytes()),
                "{name}: the plaintext shows"
            );
        }
        let python_key = SecretBox::new(python_columns_key(&golden, &master));
        assert_eq!(
            python_key.open(&sealed, context),
            Ok(plaintext.to_owned()),
            "{name}"
        );
        assert_eq!(
            python_key.open(&sealed, &format!("{context}x")),
            Err(SecretBoxError::CannotOpen),
            "{name}: another context"
        );
    }
}

/// Python's check: a value is sealed if it starts with version 1 and is at least 29 bytes long.
#[test]
fn short_or_foreign_values_are_not_sealed() {
    let secrets = columns_box(&MASTER);
    let sealed = secrets.seal("sk-fake-1234", "row 1");

    assert_eq!(secrets.open(&[], "row 1"), Err(SecretBoxError::NotSealed));
    for length in 1..OVERHEAD {
        assert_eq!(
            secrets.open(&sealed[..length], "row 1"),
            Err(SecretBoxError::NotSealed),
            "the first {length} bytes"
        );
        assert_eq!(
            secrets.open(&vec![1; length], "row 1"),
            Err(SecretBoxError::NotSealed),
            "{length} bytes of 1"
        );
    }
    for version in [0, 2, 0x10, 0x81, 0xff] {
        let mut foreign = sealed.clone();
        foreign[0] = version;
        assert_eq!(
            secrets.open(&foreign, "row 1"),
            Err(SecretBoxError::NotSealed),
            "version {version}"
        );
    }

    // At 29 bytes with version 1, the layout fits: only the tag can refuse.
    let mut shortest = vec![0; OVERHEAD];
    shortest[0] = 1;
    assert_eq!(
        secrets.open(&shortest, "row 1"),
        Err(SecretBoxError::CannotOpen)
    );
    let empty = secrets.seal("", "row 1");
    assert_eq!(empty.len(), OVERHEAD);
    assert_eq!(secrets.open(&empty, "row 1"), Ok(String::new()));

    assert_eq!(SecretBoxError::NotSealed.to_string(), "not a sealed value");
    assert_eq!(
        SecretBoxError::CannotOpen.to_string(),
        "wrong key or context, or damaged data"
    );
}

#[test]
fn a_box_never_shows_its_key() {
    let key = derive_key(&MASTER, "columns");
    let secrets = SecretBox::new(key);

    for shown in [format!("{secrets:?}"), format!("{secrets:#?}")] {
        assert_eq!(shown, "SecretBox { .. }");
    }
}

/// The database holds one box for every request: it is shared between threads, and sealing at
/// once from several of them never repeats a nonce.
#[test]
fn a_box_is_shared_between_threads() {
    fn send_and_sync<T: Send + Sync>() {}
    send_and_sync::<SecretBox>();
    send_and_sync::<SecretBoxError>();
    let secrets = columns_box(&MASTER);

    let sealed: Vec<Vec<u8>> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|worker| {
                let secrets = &secrets;
                scope.spawn(move || {
                    (0..16)
                        .map(|n| secrets.seal(&format!("sk-{worker}-{n}"), "row 1"))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("the thread finished"))
            .collect()
    });

    let nonces: BTreeSet<&[u8]> = sealed.iter().map(|value| &value[1..=NONCE_BYTES]).collect();
    assert_eq!(nonces.len(), 64, "a nonce was used twice");
    for value in &sealed {
        let opened = secrets.open(value, "row 1").expect("opens");
        assert!(opened.starts_with("sk-"), "{opened}");
    }
}

/// The Python interpreter of the repository's virtual environment.
fn python() -> std::path::PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if cfg!(windows) {
        root.join(".venv/Scripts/python.exe")
    } else {
        root.join(".venv/bin/python")
    }
}

/// Values sealed here open in the Python api: `record_sealed.py --open` checks each one.
#[test]
#[ignore = "runs the Python api from the repository's .venv"]
fn rust_sealed_values_open_in_python() {
    let golden = golden();
    let values: Vec<Value> = cases(&golden, "sealed")
        .iter()
        .map(|case| {
            let master = key_of(case, "master_hex");
            let (plaintext, context) = (string(case, "plaintext"), string(case, "context"));
            json!({
                "master_hex": hex(&master),
                "plaintext": plaintext,
                "context": context,
                "sealed_hex": hex(&columns_box(&master).seal(plaintext, context)),
            })
        })
        .collect();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/record_sealed.py");

    let mut child = Command::new(python())
        .arg("-I")
        .arg(&script)
        .arg("--open")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("{}: {error}", python().display()));
    child
        .stdin
        .take()
        .expect("a piped stdin")
        .write_all(Value::from(values).to_string().as_bytes())
        .expect("writing to Python");
    let output = child.wait_with_output().expect("Python ran");

    assert!(
        output.status.success(),
        "Python refused a value sealed in Rust:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
