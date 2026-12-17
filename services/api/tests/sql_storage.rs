//! `vt_api::adapters::sql` stores the settings as the Python api did
//! (`services/api/src/vt_api/adapters/sql/`): the same tables and rows, the API keys sealed per
//! column and bound to their row. The file is plain SQLite now, not `SQLCipher`: a v0.2 file is
//! moved aside and a fresh database made in its place.
//!
//! The first tests translate the learner-profile and LLM parts of
//! `tests/unit/test_sql_storage.py` and keep its names. Python pauses a statement with
//! `SQLAlchemy`'s events to make operations overlap; rusqlite has no such hook here (its `trace`
//! and `hooks` features are off), so those tests make the overlap with another connection on
//! the file, with `Database::run`, or by repetition.
//!
//! The rest compare with `tests/golden/sql.json`, recorded from the Python api by
//! `tests/golden/record_sql.py` (`sqlite_path`, `key_context`, the schema at revision 0005, and
//! the rows the Python repositories write), and cover what is new: the v0.2 file moved aside,
//! modes, `PRAGMA`s, concurrent saves, closing.
//!
//! The notebook settings' tests (milestone 3) translate `test_sql_storage.py`'s notebook cases
//! (`test_notebook_settings_round_trip`, `test_the_notebook_settings_table`,
//! `test_a_notebook_settings_row_without_automatic_material_reads_it_as_off`,
//! `test_unreadable_notebook_settings_fall_back`, and the `notebook_settings` case of
//! `test_a_save_that_another_commits_under_waits_instead_of_failing`). Their stored-values test
//! pins what Python's repository read from a row changed past it, checked with Python 3.14 and
//! `SQLAlchemy`: `bool()` of what SQLite holds after its column affinity for `auto_material`
//! (`'0'` is stored as the integer 0, `'false'` stays text and is true, `x'00'` is true), and
//! `NotebookSettings`' rules for `folder` (a blob is read as UTF-8 text, a number column value
//! as its text). Python's 0004→0005 upgrade test does not translate: there is one migration.
//!
//! Every test works on a real file in a temporary folder, never `:memory:`. Logs are captured on
//! the calling thread (`capture`), where the repositories and `open_database` emit them.

mod support;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, TransactionBehavior, params, params_from_iter};
use serde_json::{Value, json};
use tempfile::TempDir;
use vt_api::adapters::secret_box::{SecretBox, derive_key};
use vt_api::adapters::secret_key::{KeySource, MasterKey};
use vt_api::adapters::sql::database::{
    Database, DatabaseError, LEGACY_SUFFIX, move_aside_with, open_database, sqlite_path,
    write_single_row,
};
use vt_api::adapters::sql::learner_profile::SqlLearnerProfileRepository;
use vt_api::adapters::sql::llm_config::{SqlLlmConfigRepository, key_context};
use vt_api::adapters::sql::migrations::migrations;
use vt_api::adapters::sql::notebook_settings::SqlNotebookSettingsRepository;
use vt_api::domain::llm::{RegisteredProvider, SavedLlmSettings, TaskAssignment};
use vt_api::ports::StorageError;
use vt_api::ports::learner::LearnerProfileRepository;
use vt_api::ports::llm::LlmConfigRepository;
use vt_api::ports::notebook::NotebookSettingsRepository;
use vt_api::secret::Secret;
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfile};
use vt_contracts::llm::{LlmTask, ProviderKind};
use vt_contracts::notebook::NotebookSettings;

const GOLDEN: &str = include_str!("golden/sql.json");

/// Opaque provider ids. Creation order in the tests below is never their sort order.
const FIRST_ID: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SECOND_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const ANTHROPIC_URL: &str = "https://api.anthropic.com";
const OPENAI_URL: &str = "https://api.openai.com/v1";
const PROXY_URL: &str = "http://proxy.example:8080/v1";

const DATABASE_FILE: &str = "voice-tutor.db";

/// The first 16 bytes of every SQLite file.
const HEADER: &[u8; 16] = b"SQLite format 3\0";

/// The five tables of the Python api's revision 0005.
const TABLES: [&str; 5] = [
    "learner_profile",
    "llm_providers",
    "llm_tasks",
    "notebook_settings",
    "speech_settings",
];

const LEVELS: [CefrLevel; 5] = [
    CefrLevel::A1,
    CefrLevel::A2,
    CefrLevel::B1,
    CefrLevel::B2,
    CefrLevel::C1,
];

/// The longest any wait in these tests lasts, so a failure never hangs the run.
const WAIT: Duration = Duration::from_secs(10);

/// How long another connection, or an operation in progress, holds on while the code under
/// test is expected to wait for it.
const HOLD: Duration = Duration::from_millis(400);

// ---------------------------------------------------------------- helpers

fn golden() -> Value {
    serde_json::from_str(GOLDEN).expect("tests/golden/sql.json is JSON")
}

fn cases<'a>(golden: &'a Value, section: &str) -> &'a [Value] {
    golden[section]
        .as_array()
        .unwrap_or_else(|| panic!("sql.json has no {section}"))
}

fn string<'a>(case: &'a Value, field: &str) -> &'a str {
    case[field]
        .as_str()
        .unwrap_or_else(|| panic!("{field} is not a string in {case}"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02x}").expect("writing to a String");
        text
    })
}

fn unhex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "odd hex {text:?}");
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn master() -> MasterKey {
    MasterKey {
        value: [0x11; 32],
        source: KeySource::Environment,
        location: "VT_SECRET_KEY".to_owned(),
    }
}

fn other_master() -> MasterKey {
    MasterKey {
        value: [0x22; 32],
        ..master()
    }
}

/// What revision 0004 of the Python api binds a sealed key to: its provider and its URL.
fn python_context(provider_id: &str, base_url: &str) -> String {
    format!("llm_providers.api_key|{provider_id}|{base_url}")
}

static KEYS: AtomicUsize = AtomicUsize::new(0);

/// A fake key, different every time, built at runtime so secret scanners have no literal to
/// flag.
fn new_key() -> String {
    let number = KEYS.fetch_add(1, Ordering::SeqCst);
    format!("sk-test-{number:04}-{}", "k".repeat(24))
}

fn url_of(path: &Path) -> String {
    format!("sqlite:///{}", path.display())
}

/// `path` with `suffix` added to its file name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn open(path: &Path, master: &MasterKey) -> Arc<Database> {
    open_database(&url_of(path), master)
        .unwrap_or_else(|error| panic!("{} does not open: {error}", path.display()))
}

/// A fresh database, migrated, in a temporary folder.
struct Fixture {
    folder: TempDir,
    path: PathBuf,
    database: Arc<Database>,
}

impl Fixture {
    fn new() -> Self {
        let folder = TempDir::new().expect("a temporary folder");
        let path = folder.path().join(DATABASE_FILE);
        let database = open(&path, &master());
        Self {
            folder,
            path,
            database,
        }
    }

    fn llm(&self) -> SqlLlmConfigRepository {
        SqlLlmConfigRepository::new(Arc::clone(&self.database))
    }

    fn learner(&self) -> SqlLearnerProfileRepository {
        SqlLearnerProfileRepository::new(Arc::clone(&self.database))
    }

    fn notebook(&self) -> SqlNotebookSettingsRepository {
        SqlNotebookSettingsRepository::new(Arc::clone(&self.database))
    }

    /// Another connection on the file, to look at it or change it past the repositories.
    fn inspect(&self) -> Connection {
        Connection::open(&self.path).expect("the file opens")
    }

    fn sealed_keys(&self) -> BTreeMap<String, Option<Vec<u8>>> {
        let connection = self.inspect();
        let mut statement = connection
            .prepare("SELECT id, api_key FROM llm_providers")
            .expect("llm_providers exists");
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("the query runs")
            .collect::<Result<_, _>>()
            .expect("the rows read")
    }

    fn sealed_key(&self, provider_id: &str) -> Vec<u8> {
        self.sealed_keys()
            .remove(provider_id)
            .flatten()
            .unwrap_or_else(|| panic!("{provider_id} has no sealed key"))
    }
}

fn provider(
    id: &str,
    name: &str,
    kind: ProviderKind,
    base_url: &str,
    api_key: &str,
) -> RegisteredProvider {
    RegisteredProvider {
        id: id.to_owned(),
        name: name.to_owned(),
        kind,
        base_url: base_url.to_owned(),
        api_key: Secret::new(api_key.to_owned()),
        from_environment: false,
    }
}

fn assignment(provider_id: &str, model: &str) -> TaskAssignment {
    TaskAssignment {
        provider_id: provider_id.to_owned(),
        model: model.to_owned(),
    }
}

/// Two providers, the second with a key, and both tasks on their own provider.
fn settings(api_key: &str) -> SavedLlmSettings {
    let proxy = provider(
        FIRST_ID,
        "Work proxy",
        ProviderKind::OpenaiCompatible,
        PROXY_URL,
        "",
    );
    let hosted = provider(
        SECOND_ID,
        "Anthropic",
        ProviderKind::Anthropic,
        ANTHROPIC_URL,
        api_key,
    );
    SavedLlmSettings {
        providers: vec![proxy, hosted],
        tasks: BTreeMap::from([
            (
                LlmTask::Conversation,
                assignment(SECOND_ID, "claude-sonnet-4-5"),
            ),
            (
                LlmTask::Corrections,
                assignment(FIRST_ID, "gemma-3-4b-it-q4"),
            ),
        ]),
    }
}

/// Only a local Ollama, keyless, for the conversation.
fn only_local() -> SavedLlmSettings {
    SavedLlmSettings {
        providers: vec![provider(
            SECOND_ID,
            "Ollama",
            ProviderKind::Ollama,
            "http://localhost:11434",
            "",
        )],
        tasks: BTreeMap::from([(LlmTask::Conversation, assignment(SECOND_ID, "qwen3"))]),
    }
}

fn profile(level: CefrLevel, explanations: ExplanationLanguage) -> LearnerProfile {
    LearnerProfile {
        level,
        explanations,
    }
}

fn ids(settings: &SavedLlmSettings) -> Vec<&str> {
    settings
        .providers
        .iter()
        .map(|provider| provider.id.as_str())
        .collect()
}

fn keys_by_id(settings: &SavedLlmSettings) -> BTreeMap<&str, &str> {
    settings
        .providers
        .iter()
        .map(|provider| (provider.id.as_str(), provider.api_key.expose()))
        .collect()
}

/// Everything an error says: its message, its `Debug` and its sources'.
fn describe(error: &StorageError) -> String {
    let mut text = format!("{error} {error:?}");
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        write!(text, " {cause} {cause:?}").expect("writing to a String");
        source = cause.source();
    }
    text
}

fn count(connection: &Connection, table: &str) -> i64 {
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("the table exists")
}

fn user_version(connection: &Connection) -> i64 {
    connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("PRAGMA user_version")
}

/// Bytes that look like a `SQLCipher` file: no SQLite header, nothing readable. The same for a
/// seed every run.
fn noise(length: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let bytes = (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect::<Vec<_>>();
    assert!(!bytes.starts_with(HEADER));
    bytes
}

/// Runs `future` on a runtime of this thread; database operations still run on blocking threads.
fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime")
        .block_on(future)
}

/// Waits on a blocking thread, so the runtime goes on meanwhile.
async fn pause(duration: Duration) {
    tokio::task::spawn_blocking(move || std::thread::sleep(duration))
        .await
        .expect("a pause");
}

/// Fails the test if `done` is not true within [`WAIT`].
fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what} within {WAIT:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
        .permissions()
        .mode()
        & 0o777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

/// Every file under `folder`, with its bytes.
fn files_under(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).expect("the folder reads") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            let bytes = fs::read(&path).expect("the file reads");
            found.push((path, bytes));
        }
    }
    found
}

fn names_in(folder: &Path) -> Vec<String> {
    let mut names = fs::read_dir(folder)
        .expect("the folder reads")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>();
    names.sort();
    names
}

// ---------------------------------------------------------------- logs

/// What the code under test logged on this thread, as `tracing-subscriber` formats it: one line
/// per event, starting with its level.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("the log buffer")).into_owned()
    }

    /// The lines of events at `level` (`"ERROR"`, `"WARN"`…).
    fn at(&self, level: &str) -> Vec<String> {
        self.text()
            .lines()
            .filter(|line| line.trim_start().starts_with(&format!("{level} ")))
            .map(str::to_owned)
            .collect()
    }
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("the log buffer")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Runs `body` with every event of this thread, `TRACE` included, written to the logs returned.
fn capture<T>(body: impl FnOnce() -> T) -> (T, Logs) {
    let logs = Logs::default();
    let buffer = Arc::clone(&logs.0);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || LogWriter(Arc::clone(&buffer)))
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .without_time()
        .finish();
    support::keep_callsites_interested();
    let result = tracing::subscriber::with_default(subscriber, body);
    (result, logs)
}

/// No line holds the key, nor its sealed bytes in any of the usual spellings.
fn assert_logs_hold_no_secret(logs: &Logs, key: &str, sealed: &[u8]) {
    let text = logs.text();
    let spellings = [
        key.to_owned(),
        hex(sealed),
        hex(sealed).to_uppercase(),
        BASE64.encode(sealed),
        format!("{sealed:?}"),
    ];
    for secret in spellings {
        assert!(!text.contains(&secret), "the logs hold {secret:?}:\n{text}");
    }
}

// ---------------------------------------------------------------- the file

#[cfg(unix)]
#[test]
fn an_older_readable_file_is_made_private() {
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    fs::write(&path, b"").expect("an empty file");
    set_mode(&path, 0o644);

    open(&path, &master()).close();

    assert_eq!(mode(&path), 0o600);
}

#[cfg(unix)]
#[test]
fn the_folder_is_0700_and_the_file_0600() {
    let base = TempDir::new().expect("a temporary folder");
    let parent = base.path().join("new");
    let folder = parent.join("nested");
    let path = folder.join(DATABASE_FILE);

    let database = open(&path, &master());
    block_on(
        SqlLearnerProfileRepository::new(Arc::clone(&database))
            .save(&profile(CefrLevel::B1, ExplanationLanguage::Native)),
    )
    .expect("saves");

    // Missing folders are made, their parents too, readable by the owner alone.
    assert_eq!((mode(&parent), mode(&folder)), (0o700, 0o700));
    assert_eq!(mode(&path), 0o600);
    // SQLite gives its WAL and shared-memory files the database file's mode.
    let wal = with_suffix(&path, "-wal");
    assert!(wal.exists(), "no WAL next to the open database");
    assert_eq!(mode(&wal), 0o600);
    let shm = with_suffix(&path, "-shm");
    if shm.exists() {
        assert_eq!(mode(&shm), 0o600);
    }
    database.close();

    // An older file readable by others is made private. Its folder exists: it keeps its mode,
    // as Python's `mkdir(exist_ok=True)` keeps it.
    let shared = base.path().join("shared");
    fs::create_dir(&shared).expect("a folder");
    set_mode(&shared, 0o755);
    let older = shared.join(DATABASE_FILE);
    fs::write(&older, b"").expect("an empty file");
    set_mode(&older, 0o644);

    open(&older, &master()).close();

    assert_eq!((mode(&shared), mode(&older)), (0o755, 0o600));
}

#[test]
fn only_sqlite_files_for_now() {
    for url in [
        "postgresql://db/voice",
        "sqlite://",
        "sqlite:///:memory:",
        "mysql:///x",
    ] {
        let error = sqlite_path(url).expect_err(url);
        assert!(
            error.contains("must point to a SQLite file"),
            "{url}: {error}"
        );
        match open_database(url, &master()) {
            Err(DatabaseError::Url(message)) => assert_eq!(message, error, "{url}"),
            other => panic!("{url}: {other:?}"),
        }
    }
}

/// The same file, as far as opening it goes: Python's `Path` drops a leading `./`, Rust's keeps
/// it.
fn same_file(path: &Path, expected: &Path) -> bool {
    fn parts(path: &Path) -> Vec<Component<'_>> {
        path.components()
            .filter(|part| *part != Component::CurDir)
            .collect()
    }
    parts(path) == parts(expected)
}

#[test]
fn sqlite_path_is_the_python_one() {
    // Every case is checked, and the differences listed together.
    let golden = golden();
    let mut differences = Vec::new();
    for case in cases(&golden, "sqlite_path") {
        let (name, url) = (string(case, "name"), string(case, "url"));
        let outcome = sqlite_path(url);
        let same = match (&outcome, case.get("path")) {
            (Ok(path), Some(_)) => same_file(path, Path::new(string(case, "path"))),
            (Err(message), None) => message == string(case, "error"),
            _ => false,
        };
        if !same {
            let python = case
                .get("path")
                .or_else(|| case.get("error"))
                .unwrap_or(&Value::Null);
            differences.push(format!(
                "{name}: {url:?}\n  Rust:   {outcome:?}\n  Python: {python}"
            ));
        }
    }
    assert!(
        differences.is_empty(),
        "{} of {} differ:\n{}",
        differences.len(),
        cases(&golden, "sqlite_path").len(),
        differences.join("\n")
    );
}

#[test]
fn key_context_is_the_python_one() {
    let golden = golden();
    for case in cases(&golden, "key_context") {
        let (provider_id, base_url) = (string(case, "provider_id"), string(case, "base_url"));
        assert_eq!(
            key_context(provider_id, base_url),
            string(case, "context"),
            "{case}"
        );
    }
}

#[test]
fn a_folder_that_cannot_be_made_is_a_file_error() {
    let base = TempDir::new().expect("a temporary folder");
    let not_a_folder = base.path().join("a-file");
    fs::write(&not_a_folder, b"in the way").expect("a file");
    let path = not_a_folder.join("nested").join(DATABASE_FILE);

    match open_database(&url_of(&path), &master()) {
        Err(error @ DatabaseError::File { .. }) => {
            let message = error.to_string();
            assert!(
                message.contains(&not_a_folder.display().to_string()),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_damaged_sqlite_file_is_an_error_and_is_left_alone() {
    // A SQLite header, then a page size of 0: SQLite says "file is not a database".
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let damaged = [HEADER.as_slice(), &[0, 0], &[0xab; 4096 - 18]].concat();
    fs::write(&path, &damaged).expect("the file");

    match open_database(&url_of(&path), &master()) {
        Err(error @ (DatabaseError::Open { .. } | DatabaseError::Migrate { .. })) => {
            let message = error.to_string();
            assert!(message.contains(&path.display().to_string()), "{message}");
        }
        other => panic!("{other:?}"),
    }
    // It has the header: it is not a v0.2 file, so nothing is moved aside or written over.
    assert_eq!(fs::read(&path).expect("the file"), damaged);
    assert!(!with_suffix(&path, LEGACY_SUFFIX).exists());
}

#[test]
fn paths_with_spaces_and_accents_work() {
    let base = TempDir::new().expect("a temporary folder");
    let folder = base
        .path()
        .join("Mis documentos")
        .join("Inglés — voix é ñ 🔑");
    let path = folder.join("voice tutor ñ.db");
    let url = url_of(&path);
    let key = new_key();

    let database = open_database(&url, &master()).expect("opens");
    block_on(async {
        SqlLlmConfigRepository::new(Arc::clone(&database))
            .save(&settings(&key))
            .await
            .expect("saves");
        SqlLearnerProfileRepository::new(Arc::clone(&database))
            .save(&profile(CefrLevel::C2, ExplanationLanguage::English))
            .await
            .expect("saves");
    });
    database.close();

    // The file is where the URL says, and nothing was made elsewhere.
    assert!(path.is_file(), "{} is not a file", path.display());
    assert_eq!(names_in(base.path()), ["Mis documentos"]);
    assert!(
        names_in(&folder)
            .iter()
            .all(|name| name.starts_with("voice tutor ñ.db")),
        "{:?}",
        names_in(&folder)
    );
    let reopened = open_database(&url, &master()).expect("opens again");
    block_on(async {
        let llm = SqlLlmConfigRepository::new(Arc::clone(&reopened));
        assert_eq!(llm.load().await.expect("loads"), Some(settings(&key)));
        let learner = SqlLearnerProfileRepository::new(Arc::clone(&reopened));
        assert_eq!(
            learner.load().await.expect("loads"),
            Some(profile(CefrLevel::C2, ExplanationLanguage::English))
        );
    });
}

#[tokio::test]
async fn pragmas_are_set() {
    let fixture = Fixture::new();
    fixture
        .learner()
        .save(&profile(CefrLevel::A1, ExplanationLanguage::English))
        .await
        .expect("saves");

    let pragmas = fixture
        .database
        .run(|connection| {
            let number = |pragma: &str| {
                connection.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get::<_, i64>(0))
            };
            Ok((
                number("foreign_keys")?,
                number("secure_delete")?,
                connection.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))?,
                number("busy_timeout")?,
            ))
        })
        .await
        .expect("the PRAGMAs read");

    // A write waits up to 5 s for another connection's, as Python's sqlite3 waited (`timeout`).
    assert_eq!(pragmas, (1, 1, "wal".to_owned(), 5000));
    // WAL is a property of the file: another connection finds it too.
    let journal_mode: String = fixture
        .inspect()
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("PRAGMA journal_mode");
    assert_eq!(journal_mode, "wal");
}

// ---------------------------------------------------------------- a v0.2 file

/// Opens a database at `path`, where a v0.2 file (`old`) is, and checks that `old` went to
/// `aside`, untouched, with one warning naming it, and that a fresh SQLite file works in its
/// place.
fn moves_aside(path: &Path, old: &[u8], aside: &Path) {
    fs::write(path, old).expect("the v0.2 file");

    let (database, logs) = capture(|| open(path, &master()));
    block_on(async {
        let learner = SqlLearnerProfileRepository::new(Arc::clone(&database));
        assert_eq!(learner.load().await.expect("loads"), None);
        learner
            .save(&profile(CefrLevel::B2, ExplanationLanguage::Native))
            .await
            .expect("saves");
    });
    database.close();

    assert_eq!(fs::read(aside).expect("the file moved aside"), old);
    let fresh = fs::read(path).expect("the new file");
    assert!(
        fresh.starts_with(HEADER),
        "not a SQLite file: {:?}",
        &fresh[..fresh.len().min(16)]
    );
    #[cfg(unix)]
    assert_eq!(mode(path), 0o600, "the new file");
    let warnings = logs.at("WARN");
    assert_eq!(warnings.len(), 1, "{}", logs.text());
    assert!(
        warnings[0].contains(&aside.display().to_string()) && warnings[0].contains("again"),
        "the warning says neither where the file went nor that the settings must be entered \
         again: {}",
        warnings[0]
    );
}

#[test]
fn a_v02_sqlcipher_file_is_moved_aside_and_a_fresh_database_created() {
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let aside = with_suffix(&path, LEGACY_SUFFIX);
    assert_eq!(
        aside.file_name().and_then(|name| name.to_str()),
        Some("voice-tutor.db.sqlcipher-v0.2")
    );
    let old = noise(16 * 1024, 1);

    moves_aside(&path, &old, &aside);

    // Opened again, it is a SQLite file: nothing more is moved aside, and the profile is there.
    let (database, logs) = capture(|| open(&path, &master()));
    assert_eq!(logs.at("WARN"), Vec::<String>::new(), "{}", logs.text());
    assert_eq!(
        block_on(SqlLearnerProfileRepository::new(database).load()).expect("loads"),
        Some(profile(CefrLevel::B2, ExplanationLanguage::Native))
    );
    assert!(!with_suffix(&aside, ".1").exists());

    // That name taken, the next number is used; the file there is untouched.
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let taken = with_suffix(&path, LEGACY_SUFFIX);
    fs::write(&taken, b"an earlier v0.2 file").expect("the earlier file");

    moves_aside(&path, &noise(8 * 1024, 2), &with_suffix(&taken, ".1"));

    assert_eq!(
        fs::read(&taken).expect("the earlier file"),
        b"an earlier v0.2 file"
    );

    // And the one after.
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let taken = with_suffix(&path, LEGACY_SUFFIX);
    fs::write(&taken, b"first").expect("the first file");
    fs::write(with_suffix(&taken, ".1"), b"second").expect("the second file");

    moves_aside(&path, &noise(4 * 1024, 3), &with_suffix(&taken, ".2"));

    assert_eq!(fs::read(&taken).expect("the first file"), b"first");
    assert_eq!(
        fs::read(with_suffix(&taken, ".1")).expect("the second file"),
        b"second"
    );
}

#[test]
fn a_non_empty_file_without_the_sqlite_header_is_moved_aside() {
    let cases: [(&str, Vec<u8>); 4] = [
        ("one byte", b"x".to_vec()),
        ("the header without its NUL", b"SQLite format 3".to_vec()),
        (
            "another format's header",
            [b"SQLite format 2\0".as_slice(), &noise(4080, 4)].concat(),
        ),
        ("a short noise", noise(100, 5)),
    ];
    for (name, old) in cases {
        let folder = TempDir::new().expect("a temporary folder");
        let path = folder.path().join(DATABASE_FILE);
        let aside = with_suffix(&path, LEGACY_SUFFIX);
        eprintln!("case: {name}");

        moves_aside(&path, &old, &aside);
    }
}

#[test]
fn an_empty_file_is_used_as_it_is() {
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    fs::write(&path, b"").expect("an empty file");

    let (database, logs) = capture(|| open(&path, &master()));
    block_on(
        SqlLearnerProfileRepository::new(Arc::clone(&database))
            .save(&profile(CefrLevel::A2, ExplanationLanguage::English)),
    )
    .expect("saves");
    database.close();

    assert_eq!(logs.at("WARN"), Vec::<String>::new(), "{}", logs.text());
    assert_eq!(names_in(folder.path()), [DATABASE_FILE]);
    assert!(fs::read(&path).expect("the file").starts_with(HEADER));
}

/// The Python api ran in WAL mode: a v0.2 api that was killed leaves its latest commits in
/// `<file>-wal`. That file belongs to the old database. Left behind, SQLite deletes it when the
/// fresh database is made (a WAL next to an empty file is stale), and the v0.2 file moved aside
/// loses those commits: it must move with it.
#[test]
fn a_v02_files_wal_moves_aside_with_it() {
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let aside = with_suffix(&path, LEGACY_SUFFIX);
    let old_wal = noise(4096 + 32, 6);
    fs::write(with_suffix(&path, "-wal"), &old_wal).expect("the v0.2 WAL");

    moves_aside(&path, &noise(16 * 1024, 7), &aside);

    assert_eq!(
        fs::read(with_suffix(&aside, "-wal")).ok(),
        Some(old_wal),
        "the v0.2 WAL did not move aside with its database"
    );
}

/// The v0.2 file's shared-memory index (`<file>-shm`) goes with it too, alone or with its WAL,
/// and both follow the file to a numbered name when the first is taken.
#[test]
fn a_v02_files_shm_moves_aside_with_it() {
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let aside = with_suffix(&path, LEGACY_SUFFIX);
    let old_shm = noise(32 * 1024, 8);
    fs::write(with_suffix(&path, "-shm"), &old_shm).expect("the v0.2 shared memory");

    moves_aside(&path, &noise(16 * 1024, 9), &aside);

    assert_eq!(
        fs::read(with_suffix(&aside, "-shm")).ok(),
        Some(old_shm),
        "the v0.2 shared memory did not move aside with its database"
    );

    // The first name taken: the companions follow the file to `.1`, not to the taken name.
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let taken = with_suffix(&path, LEGACY_SUFFIX);
    fs::write(&taken, b"an earlier v0.2 file").expect("the earlier file");
    let (old_wal, old_shm) = (noise(4096 + 32, 10), noise(32 * 1024, 11));
    fs::write(with_suffix(&path, "-wal"), &old_wal).expect("the v0.2 WAL");
    fs::write(with_suffix(&path, "-shm"), &old_shm).expect("the v0.2 shared memory");
    let aside = with_suffix(&taken, ".1");

    moves_aside(&path, &noise(8 * 1024, 12), &aside);

    assert_eq!(fs::read(with_suffix(&aside, "-wal")).ok(), Some(old_wal));
    assert_eq!(fs::read(with_suffix(&aside, "-shm")).ok(), Some(old_shm));
    assert!(!with_suffix(&taken, "-wal").exists());
    assert!(!with_suffix(&taken, "-shm").exists());
    assert_eq!(
        fs::read(&taken).expect("the earlier file"),
        b"an earlier v0.2 file"
    );
}

// ---------------------------------------------------------------- a v0.2 file another program holds
//
// Upgrading from v0.2 on Windows (Review Focus 4 of milestone 5): the v0.2 api still running, or
// an antivirus scanning the file, holds it, and Windows refuses to rename a file held without
// `FILE_SHARE_DELETE`. The move aside tries again every 250 ms for up to 5 s, on the raw errors
// that say another program holds the file (32 `ERROR_SHARING_VIOLATION`, 33
// `ERROR_LOCK_VIOLATION`, 5 `ERROR_ACCESS_DENIED`) and on nothing else, and says so once. The
// fakes below refuse through `move_aside_with`'s rename and record its sleeps: no test waits.
// They give the raw codes on every system, so the rule is read from the raw code, not from the
// system the api runs on.

/// How often a held file is tried again, and for how long at most.
const HELD_RETRY_EVERY: Duration = Duration::from_millis(250);
const HELD_RETRY_FOR: Duration = Duration::from_secs(5);

/// Windows' raw errors for a file another program holds.
const SHARING_VIOLATION: i32 = 32;
const LOCK_VIOLATION: i32 = 33;
const ACCESS_DENIED: i32 = 5;

/// One call `move_aside_with` made: a rename (from, to), or a sleep.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MoveStep {
    Rename(PathBuf, PathBuf),
    Sleep(Duration),
}

/// The warning of the first refusal, in the brief's words.
fn in_use_warning(path: &Path, refusal: &io::Error) -> String {
    format!(
        "The settings database {} is in use by another program ({refusal}); trying again for up \
         to 5 s.",
        path.display()
    )
}

/// `move_aside_with` on `path`, its renames going through `rename` (after being recorded), its
/// sleeps recorded and not slept: what it returned, every step in order, and its logs.
fn move_aside_recorded(
    path: &Path,
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> (io::Result<PathBuf>, Vec<MoveStep>, Logs) {
    let steps = RefCell::new(Vec::new());
    let (moved, logs) = capture(|| {
        move_aside_with(
            path,
            |from, to| {
                steps
                    .borrow_mut()
                    .push(MoveStep::Rename(from.to_owned(), to.to_owned()));
                rename(from, to)
            },
            |pause| steps.borrow_mut().push(MoveStep::Sleep(pause)),
        )
    });
    (moved, steps.into_inner(), logs)
}

#[test]
fn a_held_file_is_retried_then_moved() {
    // The v0.2 api lets the file go after two refusals: the third try moves it.
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let aside = with_suffix(&path, LEGACY_SUFFIX);
    let old = noise(16 * 1024, 13);
    fs::write(&path, &old).expect("the v0.2 file");
    let mut refusals = 2;

    let (moved, steps, logs) = move_aside_recorded(&path, |from, to| {
        if from == path && refusals > 0 {
            refusals -= 1;
            return Err(io::Error::from_raw_os_error(SHARING_VIOLATION));
        }
        fs::rename(from, to)
    });

    assert_eq!(
        moved.as_ref().ok(),
        Some(&aside),
        "not moved after two refusals: {moved:?}; steps {steps:?}\n{}",
        logs.text()
    );
    assert_eq!(
        steps,
        [
            MoveStep::Rename(path.clone(), aside.clone()),
            MoveStep::Sleep(HELD_RETRY_EVERY),
            MoveStep::Rename(path.clone(), aside.clone()),
            MoveStep::Sleep(HELD_RETRY_EVERY),
            MoveStep::Rename(path.clone(), aside.clone()),
        ],
        "tried, then again every {HELD_RETRY_EVERY:?}, to the same name"
    );
    assert_eq!(fs::read(&aside).expect("the file moved aside"), old);
    assert!(!path.exists(), "the v0.2 file is still in place");
    let warnings = logs.at("WARN");
    assert_eq!(
        warnings.len(),
        1,
        "one warning, on the first refusal:\n{}",
        logs.text()
    );
    let expected = in_use_warning(&path, &io::Error::from_raw_os_error(SHARING_VIOLATION));
    assert!(
        warnings[0].contains(&expected),
        "the warning says neither which file nor why it waits:\n{}\nexpected: {expected}",
        warnings[0]
    );
}

#[test]
fn a_file_held_past_5_s_fails_the_start_with_the_reason() {
    // Held for good, with each of the three refusals in turn: tried every 250 ms for 5 s, then
    // the last refusal is the error, which `open_database` gives as its file error (the start
    // fails naming the file and the system's reason). The file stays where it is.
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let old = noise(4 * 1024, 14);
    fs::write(&path, &old).expect("the v0.2 file");
    let codes = [SHARING_VIOLATION, LOCK_VIOLATION, ACCESS_DENIED];
    let mut refused = Vec::new();

    let (moved, steps, logs) = move_aside_recorded(&path, |_, _| {
        let code = codes[refused.len() % codes.len()];
        refused.push(code);
        Err(io::Error::from_raw_os_error(code))
    });

    let Err(error) = moved else {
        panic!("moved although every rename was refused: {moved:?}");
    };
    assert_eq!(
        error.raw_os_error(),
        refused.last().copied(),
        "the error is not the last refusal: {error} (refused {refused:?})"
    );
    let sleeps: Vec<Duration> = steps
        .iter()
        .filter_map(|step| match step {
            MoveStep::Sleep(pause) => Some(*pause),
            MoveStep::Rename(..) => None,
        })
        .collect();
    assert!(
        sleeps.iter().all(|pause| *pause == HELD_RETRY_EVERY),
        "every pause is {HELD_RETRY_EVERY:?}: {sleeps:?}"
    );
    let waited: Duration = sleeps.iter().sum();
    assert!(
        waited > HELD_RETRY_FOR.saturating_sub(HELD_RETRY_EVERY) && waited <= HELD_RETRY_FOR,
        "it waited {waited:?} in all, not up to {HELD_RETRY_FOR:?}"
    );
    assert_eq!(
        refused.len(),
        sleeps.len() + 1,
        "a try after every pause, and none without one: {steps:?}"
    );
    assert!(
        matches!(steps.last(), Some(MoveStep::Rename(..))),
        "it slept after its last try: {steps:?}"
    );
    assert_eq!(fs::read(&path).expect("the v0.2 file"), old);
    assert!(!with_suffix(&path, LEGACY_SUFFIX).exists());
    let warnings = logs.at("WARN");
    assert_eq!(
        warnings.len(),
        1,
        "one warning, on the first refusal:\n{}",
        logs.text()
    );
    let expected = in_use_warning(&path, &io::Error::from_raw_os_error(SHARING_VIOLATION));
    assert!(warnings[0].contains(&expected), "{}", warnings[0]);
}

#[test]
fn other_errors_are_not_retried() {
    // A refusal that is not "another program holds it" fails at once: no pause, no warning.
    let cases = [
        ("not found (2)", io::Error::from_raw_os_error(2)),
        ("13", io::Error::from_raw_os_error(13)),
        ("the disk is full (112)", io::Error::from_raw_os_error(112)),
        (
            "permission denied without a raw code",
            io::Error::new(io::ErrorKind::PermissionDenied, "refused"),
        ),
        ("another error", io::Error::other("something else")),
    ];
    for (name, refusal) in cases {
        let folder = TempDir::new().expect("a temporary folder");
        let path = folder.path().join(DATABASE_FILE);
        let old = noise(4 * 1024, 15);
        fs::write(&path, &old).expect("the v0.2 file");
        let (raw, kind) = (refusal.raw_os_error(), refusal.kind());
        let mut refusal = Some(refusal);

        let (moved, steps, logs) = move_aside_recorded(&path, |_, _| {
            Err(refusal
                .take()
                .unwrap_or_else(|| io::Error::other("tried again")))
        });

        let Err(error) = moved else {
            panic!("{name}: moved although the rename was refused");
        };
        assert_eq!(
            (error.raw_os_error(), error.kind()),
            (raw, kind),
            "{name}: not the refusal: {error}"
        );
        assert_eq!(
            steps,
            [MoveStep::Rename(
                path.clone(),
                with_suffix(&path, LEGACY_SUFFIX)
            )],
            "{name}: tried again"
        );
        assert_eq!(
            logs.at("WARN"),
            Vec::<String>::new(),
            "{name}: {}",
            logs.text()
        );
        assert_eq!(fs::read(&path).expect("the v0.2 file"), old, "{name}");
    }
}

/// The v0.2 file and its companions, as suffixes of its name.
const V02_FILES: [&str; 3] = ["", "-wal", "-shm"];

/// The v0.2 file, its WAL and its shared memory, written at `path`, with what each holds, in the
/// order of [`V02_FILES`].
fn v02_files(path: &Path, seed: u64) -> [Vec<u8>; 3] {
    let files = [
        noise(16 * 1024, seed),
        noise(4096 + 32, seed + 1),
        noise(32 * 1024, seed + 2),
    ];
    for (suffix, bytes) in V02_FILES.iter().zip(&files) {
        fs::write(with_suffix(path, suffix), bytes).expect("a v0.2 file");
    }
    files
}

/// A v0.2 WAL that cannot be moved (an error other than "held", or held past 5 s) fails the move,
/// and leaves the v0.2 files as they were: the file at its name, beside its WAL and shared
/// memory, nothing half-moved. A move that left the file moved aside and its WAL behind would
/// let the next start make a fresh database beside that WAL, which SQLite then deletes (the v0.2
/// commits in it lost). Left in place, the next start redoes the whole move.
#[test]
fn a_wal_that_cannot_be_moved_leaves_the_v02_files_in_place() {
    type Refusal = fn() -> io::Error;
    let cases: [(&str, Refusal); 2] = [
        ("the disk is full (112)", || {
            io::Error::from_raw_os_error(112)
        }),
        ("held past 5 s", || {
            io::Error::from_raw_os_error(SHARING_VIOLATION)
        }),
    ];
    for (name, refusal) in cases {
        let folder = TempDir::new().expect("a temporary folder");
        let path = folder.path().join(DATABASE_FILE);
        let aside = with_suffix(&path, LEGACY_SUFFIX);
        let olds = v02_files(&path, 20);
        let mut before = files_under(folder.path());
        before.sort();
        let wal = with_suffix(&path, "-wal");

        let (moved, steps, logs) = move_aside_recorded(&path, |from, to| {
            if from == wal {
                return Err(refusal());
            }
            fs::rename(from, to)
        });

        let Err(error) = moved else {
            panic!("{name}: moved although the WAL could not be: {moved:?}; steps {steps:?}");
        };
        assert_eq!(
            error.raw_os_error(),
            refusal().raw_os_error(),
            "{name}: not the WAL's refusal: {error}"
        );
        let mut after = files_under(folder.path());
        after.sort();
        assert!(
            after == before,
            "{name}: the v0.2 files are not as they were (moved aside or half-moved): before \
             {:?}, after {:?}; steps {steps:?}\n{}",
            names_in_sorted(&before),
            names_in_sorted(&after),
            logs.text()
        );

        // The next start, the WAL let go: the whole move is done.
        let moved = move_aside_with(&path, |from, to| fs::rename(from, to), |_| {});
        assert_eq!(
            moved.as_ref().ok(),
            Some(&aside),
            "{name}: the next start did not move it: {moved:?}"
        );
        for (suffix, old) in V02_FILES.iter().zip(&olds) {
            assert_eq!(
                fs::read(with_suffix(&aside, suffix)).ok().as_ref(),
                Some(old),
                "{name}: the v0.2 file{suffix} did not move aside on the next start"
            );
            assert!(
                !with_suffix(&path, suffix).exists(),
                "{name}: the v0.2 file{suffix} stayed"
            );
        }
    }
}

/// The names of `files`, as [`names_in`] gives a folder's.
fn names_in_sorted(files: &[(PathBuf, Vec<u8>)]) -> Vec<String> {
    let mut names: Vec<String> = files
        .iter()
        .map(|(file, _)| {
            file.file_name()
                .expect("a file name")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// The shared memory holds no data (SQLite rebuilds it from the WAL): one that cannot be moved
/// (an error other than "held", or held past 5 s) does not stop the move. The file and its WAL
/// are moved aside whole and the move succeeds.
#[test]
fn an_shm_that_cannot_be_moved_does_not_stop_the_move() {
    type Refusal = fn() -> io::Error;
    let cases: [(&str, Refusal); 2] = [
        ("the disk is full (112)", || {
            io::Error::from_raw_os_error(112)
        }),
        ("held past 5 s", || {
            io::Error::from_raw_os_error(SHARING_VIOLATION)
        }),
    ];
    for (name, refusal) in cases {
        let folder = TempDir::new().expect("a temporary folder");
        let path = folder.path().join(DATABASE_FILE);
        let aside = with_suffix(&path, LEGACY_SUFFIX);
        let [old, old_wal, _] = v02_files(&path, 30);
        let shm = with_suffix(&path, "-shm");

        let (moved, steps, logs) = move_aside_recorded(&path, |from, to| {
            if from == shm {
                return Err(refusal());
            }
            fs::rename(from, to)
        });

        assert_eq!(
            moved.as_ref().ok(),
            Some(&aside),
            "{name}: the shared memory stopped the move: {moved:?}; steps {steps:?}\n{}",
            logs.text()
        );
        assert_eq!(fs::read(&aside).ok(), Some(old), "{name}: the v0.2 file");
        assert_eq!(
            fs::read(with_suffix(&aside, "-wal")).ok(),
            Some(old_wal),
            "{name}: the v0.2 WAL did not move aside with its database"
        );
        assert!(!path.exists(), "{name}: the v0.2 file is still in place");
        assert!(
            !with_suffix(&path, "-wal").exists(),
            "{name}: the v0.2 WAL is still in place"
        );
    }
}

/// The file just moved aside is often held for a moment (an antivirus scans a file it sees
/// renamed): when its WAL cannot follow, bringing it back is tried again while it is held, as
/// every other rename of the move is. Left aside, the next start would make a fresh database
/// beside v0.2's WAL.
#[test]
fn a_moved_file_held_when_brought_back_is_tried_again() {
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let aside = with_suffix(&path, LEGACY_SUFFIX);
    v02_files(&path, 40);
    let mut before = files_under(folder.path());
    before.sort();
    let wal = with_suffix(&path, "-wal");
    let mut held_once = true;

    let (moved, steps, logs) = move_aside_recorded(&path, |from, to| {
        if from == wal {
            return Err(io::Error::from_raw_os_error(112));
        }
        if from == aside && std::mem::take(&mut held_once) {
            return Err(io::Error::from_raw_os_error(SHARING_VIOLATION));
        }
        fs::rename(from, to)
    });

    assert_eq!(
        moved.as_ref().map_err(io::Error::raw_os_error).err(),
        Some(Some(112)),
        "not the WAL's refusal: {moved:?}"
    );
    let mut after = files_under(folder.path());
    after.sort();
    assert!(
        after == before,
        "the file was not brought back once let go: before {:?}, after {:?}; steps {steps:?}\n{}",
        names_in_sorted(&before),
        names_in_sorted(&after),
        logs.text()
    );
}

/// When the file cannot be brought back at all, the error is still the WAL's (the reason the
/// move failed), and a WARN says where the v0.2 file is now and where it belongs.
#[test]
fn a_moved_file_that_cannot_be_brought_back_is_told() {
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let aside = with_suffix(&path, LEGACY_SUFFIX);
    let [old, old_wal, _] = v02_files(&path, 50);
    let wal = with_suffix(&path, "-wal");

    let (moved, steps, logs) = move_aside_recorded(&path, |from, to| {
        if from == wal {
            return Err(io::Error::from_raw_os_error(112));
        }
        if from == aside {
            return Err(io::Error::other("refused"));
        }
        fs::rename(from, to)
    });

    assert_eq!(
        moved.as_ref().map_err(io::Error::raw_os_error).err(),
        Some(Some(112)),
        "not the WAL's refusal: {moved:?}; steps {steps:?}"
    );
    assert_eq!(
        fs::read(&aside).ok(),
        Some(old),
        "the v0.2 file is not aside"
    );
    assert_eq!(fs::read(&wal).ok(), Some(old_wal), "the v0.2 WAL moved");
    let warnings = logs.at("WARN");
    assert!(
        warnings.iter().any(|warning| {
            warning.contains(&aside.display().to_string())
                && warning.contains(&path.display().to_string())
        }),
        "no warning names where the v0.2 file is and where it belongs:\n{}",
        logs.text()
    );
}

/// A real hold on Windows: the file opened by another handle without `FILE_SHARE_DELETE`, let go
/// after 1 s. The start waits for it, says why once, then moves it aside intact and makes a fresh
/// database. Two holds: SQLite's own (read and write shared, as the v0.2 api held it), and none
/// shared at all (`share_mode(0)`, as a scanner may hold it), which also refuses the start's read
/// of the file's first bytes.
#[cfg(windows)]
#[test]
fn a_v02_file_held_without_share_delete_is_moved_once_released() {
    use std::os::windows::fs::OpenOptionsExt as _;

    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;
    const RELEASED_AFTER: Duration = Duration::from_secs(1);
    let holds = [
        ("as SQLite holds it", FILE_SHARE_READ | FILE_SHARE_WRITE),
        ("shared with nobody", 0),
    ];
    for (name, share) in holds {
        let folder = TempDir::new().expect("a temporary folder");
        let path = folder.path().join(DATABASE_FILE);
        let aside = with_suffix(&path, LEGACY_SUFFIX);
        let old = noise(16 * 1024, 16);
        fs::write(&path, &old).expect("the v0.2 file");
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(share)
            .open(&path)
            .expect("the v0.2 file, held");
        let releasing = std::thread::spawn(move || {
            std::thread::sleep(RELEASED_AFTER);
            drop(held);
        });

        let started = Instant::now();
        let (opened, logs) = capture(|| open_database(&url_of(&path), &master()));
        let took = started.elapsed();
        releasing.join().expect("the hold is let go");

        let database = opened.unwrap_or_else(|error| panic!("{name}: the start failed: {error}"));
        database.close();
        assert!(
            took >= RELEASED_AFTER.saturating_sub(HELD_RETRY_EVERY) && took < HELD_RETRY_FOR,
            "{name}: opened after {took:?}, the file held for {RELEASED_AFTER:?}"
        );
        assert_eq!(
            fs::read(&aside).expect("the file moved aside"),
            old,
            "{name}"
        );
        assert!(
            fs::read(&path).expect("the new file").starts_with(HEADER),
            "{name}: not a fresh SQLite file"
        );
        let warnings = logs.at("WARN");
        assert_eq!(warnings.len(), 2, "{name}:\n{}", logs.text());
        assert!(
            warnings[0].contains(&format!(
                "The settings database {} is in use by another program (",
                path.display()
            )) && warnings[0].contains("); trying again for up to 5 s."),
            "{name}: the first warning does not say why the start waits: {}",
            warnings[0]
        );
        assert!(
            warnings[1].contains(&aside.display().to_string()),
            "{name}: the second warning does not say where the file went: {}",
            warnings[1]
        );
    }
}

#[test]
fn a_folder_at_the_files_path_is_a_file_error_and_is_left_alone() {
    let base = TempDir::new().expect("a temporary folder");
    let path = base.path().join(DATABASE_FILE);
    fs::create_dir(&path).expect("a folder");
    fs::write(path.join("inside.txt"), b"kept").expect("a file inside");

    match open_database(&url_of(&path), &master()) {
        Err(error @ DatabaseError::File { .. }) => {
            let message = error.to_string();
            assert!(message.contains(&path.display().to_string()), "{message}");
        }
        other => panic!("{other:?}"),
    }
    // Not taken for a v0.2 file: nothing is moved.
    assert_eq!(fs::read(path.join("inside.txt")).expect("kept"), b"kept");
    assert!(!with_suffix(&path, LEGACY_SUFFIX).exists());
}

#[test]
fn a_file_from_a_newer_version_is_a_migrate_error_and_is_left_alone() {
    // A newer api migrated it further. This one cannot know that schema, so it does not start,
    // and it changes nothing: no move aside, no migration back, the settings kept.
    let fixture = Fixture::new();
    block_on(
        fixture
            .learner()
            .save(&profile(CefrLevel::B2, ExplanationLanguage::Native)),
    )
    .expect("saves");
    fixture.database.close();
    let newer = user_version(&fixture.inspect()) + 1;
    fixture
        .inspect()
        .pragma_update(None, "user_version", newer)
        .expect("a newer version");

    match open_database(&url_of(&fixture.path), &master()) {
        Err(error @ DatabaseError::Migrate { .. }) => {
            let message = error.to_string();
            assert!(
                message.contains(&fixture.path.display().to_string()),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }

    let connection = fixture.inspect();
    assert_eq!(user_version(&connection), newer);
    assert_eq!(
        rows_as_json(
            &connection,
            "SELECT level, explanations FROM learner_profile"
        ),
        [json!(["B2", "native"])]
    );
    assert!(!with_suffix(&fixture.path, LEGACY_SUFFIX).exists());
}

#[test]
fn a_migration_that_fails_halfway_loses_nothing() {
    // Python's test of this name fails revision 0004 on a full disk. Here the first migration
    // fails at its third table, which a SQLite file made elsewhere already has: what it did
    // before is undone, the file is as it was, and the api does not start.
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    Connection::open(&path)
        .expect("a new file")
        .execute_batch(
            "CREATE TABLE learner_profile (note TEXT); \
             INSERT INTO learner_profile VALUES ('kept');",
        )
        .expect("another schema");

    match open_database(&url_of(&path), &master()) {
        Err(DatabaseError::Migrate { .. }) => {}
        other => panic!("{other:?}"),
    }

    let connection = Connection::open(&path).expect("the file opens");
    assert_eq!(table_names(&connection), ["learner_profile"]);
    assert_eq!(user_version(&connection), 0);
    assert_eq!(
        rows_as_json(&connection, "SELECT note FROM learner_profile"),
        [json!(["kept"])]
    );
}

// ---------------------------------------------------------------- the schema

/// The parenthesis at `opening` closes at the returned index.
fn closing(text: &str, opening: usize) -> usize {
    let mut depth = 0_i32;
    for (at, byte) in text.bytes().enumerate().skip(opening) {
        match byte {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return at;
        }
    }
    panic!("unbalanced parentheses in {text:?}");
}

/// The SQL without `--` and `/* */` comments.
fn without_comments(sql: &str) -> String {
    let mut text = String::new();
    let mut rest = sql;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("--") {
            rest = after.find('\n').map_or("", |end| &after[end..]);
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.find("*/").map_or("", |end| &after[end + 2..]);
        } else {
            let next = rest.chars().next().expect("not empty");
            text.push(next);
            rest = &rest[next.len_utf8()..];
        }
    }
    text
}

/// Each `CONSTRAINT <name> <kind> (<body>)` of a `CREATE TABLE`, as `record_sql.py` reads them:
/// the name, the kind in capitals with single spaces, the body without whitespace.
fn constraints(sql: &str) -> Vec<Value> {
    const KEYWORD: &str = "CONSTRAINT";
    let sql = without_comments(sql);
    let upper = sql.to_ascii_uppercase();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = upper[from..].find(KEYWORD).map(|at| from + at) {
        let rest = &sql[at + KEYWORD.len()..];
        let opening = rest.find('(').expect("a constraint has a body");
        let mut head = rest[..opening].split_whitespace();
        let name = head.next().expect("a constraint has a name");
        let kind = head
            .map(str::to_ascii_uppercase)
            .collect::<Vec<_>>()
            .join(" ");
        let body = rest[opening..=closing(rest, opening)]
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect::<String>();
        found.push(json!([name, kind, body]));
        from = at + KEYWORD.len();
    }
    found
}

/// A value as JSON: blobs in hex.
fn json_of(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => json!(number),
        ValueRef::Real(number) => json!(number),
        ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
        ValueRef::Blob(bytes) => json!(hex(bytes)),
    }
}

/// Every row of `sql` as a JSON array of its values.
fn rows_as_json(connection: &Connection, sql: &str) -> Vec<Value> {
    let mut statement = connection.prepare(sql).expect(sql);
    let width = statement.column_count();
    statement
        .query_map([], |row| {
            (0..width)
                .map(|column| row.get_ref(column).map(json_of))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array)
        })
        .expect(sql)
        .collect::<Result<_, _>>()
        .expect(sql)
}

/// Rows ordered as Python sorts lists: by their text fields, in order (numbers never decide here).
fn by_text_fields(left: &Value, right: &Value) -> std::cmp::Ordering {
    let texts = |row: &Value| {
        row.as_array()
            .expect("a row")
            .iter()
            .filter_map(|field| field.as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    texts(left).cmp(&texts(right))
}

/// The schema of a file, as `record_sql.py` records it.
fn schema_of(connection: &Connection) -> Value {
    let mut tables = serde_json::Map::new();
    for table in TABLES {
        let listed = rows_as_json(
            connection,
            &format!("SELECT type, ncol, wr, strict FROM pragma_table_list WHERE name = '{table}'"),
        );
        let sql: String = connection
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .unwrap_or_else(|error| panic!("no table {table}: {error}"));
        let mut indexes = rows_as_json(
            connection,
            &format!("SELECT name, \"unique\", origin, partial FROM pragma_index_list('{table}')"),
        );
        indexes.sort_by(by_text_fields);
        tables.insert(
            table.to_owned(),
            json!({
                "table_list": listed.first().cloned().unwrap_or(Value::Null),
                "table_info": rows_as_json(connection, &format!("PRAGMA table_info({table})")),
                "constraints": constraints(&sql),
                "index_list": indexes,
                "foreign_key_list":
                    rows_as_json(connection, &format!("PRAGMA foreign_key_list({table})")),
            }),
        );
    }
    let mut objects = rows_as_json(
        connection,
        "SELECT type, name, tbl_name FROM sqlite_master WHERE type != 'table'",
    );
    objects.sort_by(by_text_fields);
    json!({ "tables": tables, "objects": objects })
}

fn table_names(connection: &Connection) -> Vec<String> {
    let mut statement = connection
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' \
             ESCAPE '\\' ORDER BY name",
        )
        .expect("sqlite_master");
    statement
        .query_map([], |row| row.get(0))
        .expect("sqlite_master")
        .collect::<Result<_, _>>()
        .expect("sqlite_master")
}

fn assert_schema_is_pythons(connection: &Connection, made_by: &str) {
    let golden = golden();
    let expected = &golden["schema"];
    assert_eq!(table_names(connection), TABLES, "{made_by}");
    let schema = schema_of(connection);
    for table in TABLES {
        assert_eq!(
            schema["tables"][table], expected["tables"][table],
            "{made_by}: {table}"
        );
    }
    assert_eq!(schema["objects"], expected["objects"], "{made_by}");
}

#[test]
fn the_schema_is_the_python_one_at_revision_0005() {
    let fixture = Fixture::new();
    assert_schema_is_pythons(&fixture.inspect(), "open_database");

    // The migrations alone, on an empty file, make the same.
    let mut connection =
        Connection::open(fixture.folder.path().join("migrated.db")).expect("an empty file opens");
    migrations()
        .to_latest(&mut connection)
        .expect("the migrations run");
    assert_schema_is_pythons(&connection, "migrations()");
}

#[test]
fn the_learner_profile_table_holds_a_single_row() {
    let fixture = Fixture::new();
    let connection = fixture.inspect();

    let error = connection
        .execute(
            "INSERT INTO learner_profile (id, level, explanations) VALUES (2, 'A1', 'english')",
            [],
        )
        .expect_err("a second row");

    assert!(
        error.to_string().contains("CHECK constraint failed"),
        "{error}"
    );
}

#[test]
fn migrations_are_idempotent_once_at_head() {
    // Python's `test_migrations_go_down_and_up_again`, without the way down: the Rust
    // migrations have none.
    let fixture = Fixture::new();
    block_on(
        fixture
            .learner()
            .save(&profile(CefrLevel::B1, ExplanationLanguage::Native)),
    )
    .expect("saves");
    let mut connection = fixture.inspect();
    let version = user_version(&connection);
    assert!(version >= 1, "PRAGMA user_version is {version}");
    assert_eq!(
        migrations()
            .pending_migrations(&connection)
            .expect("the version reads"),
        0
    );

    for _ in 0..2 {
        migrations()
            .to_latest(&mut connection)
            .expect("at head, migrating again changes nothing");
    }

    assert_eq!(user_version(&connection), version);
    assert_eq!(
        block_on(fixture.learner().load()).expect("loads"),
        Some(profile(CefrLevel::B1, ExplanationLanguage::Native))
    );
}

#[test]
fn reopening_keeps_what_was_saved() {
    let fixture = Fixture::new();
    let key = new_key();
    block_on(async {
        fixture.llm().save(&settings(&key)).await.expect("saves");
        fixture
            .learner()
            .save(&profile(CefrLevel::C1, ExplanationLanguage::English))
            .await
            .expect("saves");
    });
    let version = user_version(&fixture.inspect());
    fixture.database.close();

    let (reopened, logs) = capture(|| open(&fixture.path, &master()));

    block_on(async {
        let llm = SqlLlmConfigRepository::new(Arc::clone(&reopened));
        assert_eq!(llm.load().await.expect("loads"), Some(settings(&key)));
        let learner = SqlLearnerProfileRepository::new(Arc::clone(&reopened));
        assert_eq!(
            learner.load().await.expect("loads"),
            Some(profile(CefrLevel::C1, ExplanationLanguage::English))
        );
    });
    assert_eq!(user_version(&fixture.inspect()), version);
    assert_eq!(logs.at("WARN"), Vec::<String>::new(), "{}", logs.text());
    assert!(!with_suffix(&fixture.path, LEGACY_SUFFIX).exists());
}

// ---------------------------------------------------------------- write_single_row

/// The single row of `learner_profile`: id, level, explanations, the type of `updated_at`, its
/// value, and whether it is now (within 5 minutes).
fn learner_row(connection: &Connection) -> Vec<Value> {
    let rows = rows_as_json(
        connection,
        "SELECT id, level, explanations, typeof(updated_at), updated_at, \
         updated_at >= datetime('now', '-5 minutes') FROM learner_profile",
    );
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows[0].as_array().expect("a row").clone()
}

#[tokio::test]
async fn write_single_row_inserts_when_there_is_no_row() {
    let fixture = Fixture::new();

    fixture
        .database
        .run(|connection| {
            let transaction = connection.transaction()?;
            write_single_row(
                &transaction,
                "learner_profile",
                &[("level", &"B2"), ("explanations", &"native")],
            )?;
            // A column left out takes its default: Automatic material is off.
            write_single_row(&transaction, "notebook_settings", &[("folder", &"/notes")])?;
            transaction.commit()
        })
        .await
        .expect("writes");

    let connection = fixture.inspect();
    let row = learner_row(&connection);
    assert_eq!(
        row[..4],
        [json!(1), json!("B2"), json!("native"), json!("text")]
    );
    assert_eq!(row[5], json!(1), "updated_at is not now: {}", row[4]);
    let notebook = rows_as_json(
        &connection,
        "SELECT id, folder, auto_material FROM notebook_settings",
    );
    assert_eq!(notebook, [json!([1, "/notes", 0])]);
}

#[tokio::test]
async fn write_single_row_updates_the_row_in_place() {
    let fixture = Fixture::new();
    let write = |values: Vec<(&'static str, &'static str)>| {
        fixture.database.run(move |connection| {
            let transaction = connection.transaction()?;
            let values = values
                .iter()
                .map(|(column, value)| (*column, value as &dyn rusqlite::ToSql))
                .collect::<Vec<_>>();
            write_single_row(&transaction, "learner_profile", &values)?;
            transaction.commit()
        })
    };
    write(vec![("level", "A2"), ("explanations", "english")])
        .await
        .expect("inserts");
    let connection = fixture.inspect();
    connection
        .execute(
            "UPDATE learner_profile SET updated_at = '2000-01-01 00:00:00'",
            [],
        )
        .expect("an old time");

    write(vec![("level", "C1")]).await.expect("updates");

    let row = learner_row(&connection);
    // The column left out keeps its value; `updated_at` is set again.
    assert_eq!(
        row[..4],
        [json!(1), json!("C1"), json!("english"), json!("text")]
    );
    assert_ne!(row[4], json!("2000-01-01 00:00:00"));
    assert_eq!(row[5], json!(1), "updated_at is not now: {}", row[4]);
}

// ---------------------------------------------------------------- what Python wrote

/// `[column, typeof, value]` for each column of each row, as `record_sql.py` records them:
/// blobs in hex, `updated_at` by its type only.
fn rows_of(connection: &Connection, table: &str, order_by: &str) -> Vec<Value> {
    let sql = format!("SELECT * FROM {table} ORDER BY {order_by}");
    let mut statement = connection.prepare(&sql).expect(&sql);
    let columns = statement
        .column_names()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    statement
        .query_map([], |row| {
            let mut cells = Vec::new();
            for (index, column) in columns.iter().enumerate() {
                let value = row.get_ref(index)?;
                let kind = match value {
                    ValueRef::Null => "null",
                    ValueRef::Integer(_) => "integer",
                    ValueRef::Real(_) => "real",
                    ValueRef::Text(_) => "text",
                    ValueRef::Blob(_) => "blob",
                };
                let value = if column == "updated_at" {
                    Value::Null
                } else {
                    json_of(value)
                };
                cells.push(json!([column, kind, value]));
            }
            Ok(Value::Array(cells))
        })
        .expect(&sql)
        .collect::<Result<_, _>>()
        .expect(&sql)
}

fn golden_master(rows: &Value) -> MasterKey {
    MasterKey {
        value: unhex(string(rows, "master_hex"))
            .try_into()
            .expect("a 32-byte master"),
        ..master()
    }
}

/// The settings `record_sql.py` saved through the Python repository.
fn golden_settings(rows: &Value) -> SavedLlmSettings {
    let providers = rows["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .map(|saved| {
            provider(
                string(saved, "id"),
                string(saved, "name"),
                serde_json::from_value(saved["kind"].clone()).expect("a kind"),
                string(saved, "base_url"),
                string(saved, "plaintext"),
            )
        })
        .collect();
    let tasks = rows["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .map(|saved| {
            (
                serde_json::from_value(saved["task"].clone()).expect("a task"),
                assignment(string(saved, "provider_id"), string(saved, "model")),
            )
        })
        .collect();
    SavedLlmSettings { providers, tasks }
}

fn golden_profile(rows: &Value) -> LearnerProfile {
    serde_json::from_value(rows["learner"].clone()).expect("a learner profile")
}

/// Writes Python's rows as they are; `updated_at` takes its default.
fn insert_rows(connection: &Connection, table: &str, rows: &Value) {
    for row in rows.as_array().expect("rows") {
        let cells = row
            .as_array()
            .expect("cells")
            .iter()
            .filter(|cell| cell[0] != "updated_at")
            .collect::<Vec<_>>();
        let columns = cells
            .iter()
            .map(|cell| cell[0].as_str().expect("a column"))
            .collect::<Vec<_>>()
            .join(", ");
        let placeholders = vec!["?"; cells.len()].join(", ");
        let values = cells.iter().map(|cell| match cell[1].as_str() {
            Some("null") => SqlValue::Null,
            Some("integer") => SqlValue::Integer(cell[2].as_i64().expect("an integer")),
            Some("text") => SqlValue::Text(cell[2].as_str().expect("a text").to_owned()),
            Some("blob") => SqlValue::Blob(unhex(cell[2].as_str().expect("hex"))),
            other => panic!("a {other:?} cell in {row}"),
        });
        connection
            .execute(
                &format!("INSERT INTO {table} ({columns}) VALUES ({placeholders})"),
                params_from_iter(values),
            )
            .unwrap_or_else(|error| panic!("{table}: {error}"));
    }
}

#[test]
fn rows_python_wrote_load_in_rust() {
    let golden = golden();
    let rows = &golden["rows"];
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let database = open(&path, &golden_master(rows));
    let connection = Connection::open(&path).expect("the file opens");
    for table in ["llm_providers", "llm_tasks", "learner_profile"] {
        insert_rows(&connection, table, &rows["tables"][table]);
    }

    let (llm, learner) = block_on(async {
        (
            SqlLlmConfigRepository::new(Arc::clone(&database))
                .load()
                .await,
            SqlLearnerProfileRepository::new(Arc::clone(&database))
                .load()
                .await,
        )
    });

    assert_eq!(llm.expect("loads"), Some(golden_settings(rows)));
    assert_eq!(learner.expect("loads"), Some(golden_profile(rows)));
}

/// The row with its `api_key` value replaced by its length in bytes, and the bytes.
fn without_sealed_value(row: &Value) -> (Value, Option<Vec<u8>>) {
    let mut row = row.clone();
    let mut sealed = None;
    for cell in row.as_array_mut().expect("cells") {
        if cell[0] == "api_key" && cell[1] == "blob" {
            let bytes = unhex(cell[2].as_str().expect("hex"));
            cell[2] = json!(bytes.len());
            sealed = Some(bytes);
        }
    }
    (row, sealed)
}

#[test]
fn rust_writes_the_rows_python_writes() {
    let golden = golden();
    let rows = &golden["rows"];
    let folder = TempDir::new().expect("a temporary folder");
    let path = folder.path().join(DATABASE_FILE);
    let master = golden_master(rows);
    let database = open(&path, &master);
    block_on(async {
        SqlLlmConfigRepository::new(Arc::clone(&database))
            .save(&golden_settings(rows))
            .await
            .expect("saves");
        // As `record_sql.py` saves them: the second profile updates the first.
        let learner = SqlLearnerProfileRepository::new(Arc::clone(&database));
        let first = profile(CefrLevel::A2, ExplanationLanguage::English);
        learner.save(&first).await.expect("saves");
        learner.save(&golden_profile(rows)).await.expect("saves");
    });
    let connection = Connection::open(&path).expect("the file opens");
    let columns = SecretBox::new(derive_key(&master.value, "columns"));

    let written = rows_of(&connection, "llm_providers", "position");
    let expected = rows["tables"]["llm_providers"].as_array().expect("rows");
    let providers = rows["providers"].as_array().expect("providers");
    assert_eq!(written.len(), expected.len());
    for ((rust, python), saved) in written.iter().zip(expected).zip(providers) {
        // The sealed values differ (a fresh nonce each); both open to the key, with Python's
        // context.
        let (rust, rust_sealed) = without_sealed_value(rust);
        let (python, python_sealed) = without_sealed_value(python);
        assert_eq!(rust, python);
        let (context, plaintext) = (string(saved, "context"), string(saved, "plaintext"));
        match (rust_sealed, python_sealed) {
            (None, None) => assert_eq!(plaintext, ""),
            (Some(rust), Some(python)) => {
                assert_eq!(columns.open(&rust, context), Ok(plaintext.to_owned()));
                assert_eq!(columns.open(&python, context), Ok(plaintext.to_owned()));
                assert_ne!(rust, python, "a fresh nonce");
            }
            sealed => panic!("{}: {sealed:?}", string(saved, "name")),
        }
    }
    assert_eq!(
        rows_of(&connection, "llm_tasks", "task"),
        *rows["tables"]["llm_tasks"].as_array().expect("rows")
    );
    assert_eq!(
        rows_of(&connection, "learner_profile", "id"),
        *rows["tables"]["learner_profile"].as_array().expect("rows")
    );
}

#[test]
fn sealed_keys_open_with_the_columns_key_and_their_row() {
    let fixture = Fixture::new();
    let key = new_key();
    block_on(fixture.llm().save(&settings(&key))).expect("saves");
    let sealed = fixture.sealed_key(SECOND_ID);
    let context = python_context(SECOND_ID, ANTHROPIC_URL);
    let master = master();

    let columns = SecretBox::new(derive_key(&master.value, "columns"));
    assert_eq!(columns.open(&sealed, &context), Ok(key.clone()));
    assert_eq!(
        fixture.database.secrets().open(&sealed, &context),
        Ok(key.clone())
    );
    // Python's layout: version 1, a 12-byte nonce, then the ciphertext and a 16-byte tag.
    assert_eq!(sealed[0], 1);
    assert_eq!(sealed.len(), 1 + 12 + key.len() + 16);
    // Neither the master itself nor another purpose's key opens it, nor another row.
    assert!(
        SecretBox::new(master.value)
            .open(&sealed, &context)
            .is_err()
    );
    let sqlcipher = SecretBox::new(derive_key(&master.value, "sqlcipher"));
    assert!(sqlcipher.open(&sealed, &context).is_err());
    let other_row = python_context(FIRST_ID, ANTHROPIC_URL);
    assert!(columns.open(&sealed, &other_row).is_err());
}

// ---------------------------------------------------------------- LLM settings

#[tokio::test]
async fn nothing_saved_yet() {
    let fixture = Fixture::new();

    assert_eq!(fixture.llm().load().await.expect("loads"), None);
}

#[tokio::test]
async fn repository_round_trip() {
    let fixture = Fixture::new();
    let repository = fixture.llm();
    let key = new_key();

    repository.save(&settings(&key)).await.expect("saves");
    let loaded = repository
        .load()
        .await
        .expect("loads")
        .expect("something saved");

    assert_eq!(loaded, settings(&key));
    // Creation order, which is not the order of the names, the ids or the presets.
    assert_eq!(ids(&loaded), [FIRST_ID, SECOND_ID]);
    assert_eq!(loaded.providers[1].api_key.expose(), key);
    assert!(
        loaded
            .providers
            .iter()
            .all(|provider| !provider.from_environment)
    );
    // Stored as Python stored it: the creation order in `position`, from 0.
    let positions = rows_as_json(
        &fixture.inspect(),
        "SELECT id, position FROM llm_providers ORDER BY position",
    );
    assert_eq!(positions, [json!([FIRST_ID, 0]), json!([SECOND_ID, 1])]);
}

#[tokio::test]
async fn only_tasks_saved_is_not_nothing_saved() {
    // Conversation on the environment's provider with another model: there is no provider row,
    // but the choice of model is saved, so `load` returns it instead of `None`.
    let fixture = Fixture::new();
    let repository = fixture.llm();
    let on_environment = SavedLlmSettings {
        providers: Vec::new(),
        tasks: BTreeMap::from([(
            LlmTask::Conversation,
            assignment("environment", "gemma-3-12b-it"),
        )]),
    };

    repository.save(&on_environment).await.expect("saves");

    assert_eq!(
        repository.load().await.expect("loads"),
        Some(on_environment)
    );
}

#[tokio::test]
async fn keys_are_sealed_inside_the_encrypted_file() {
    // The file is no longer encrypted as a whole: the sealing alone keeps the key off the disk.
    let fixture = Fixture::new();
    let key = new_key();
    fixture.llm().save(&settings(&key)).await.expect("saves");

    let sealed = fixture.sealed_keys();

    // An empty key is stored as NULL.
    assert_eq!(sealed[FIRST_ID], None);
    let hosted = sealed[SECOND_ID].as_ref().expect("a sealed key");
    assert!(!contains(hosted, key.as_bytes()));
    let assert_not_on_disk = || {
        for (path, bytes) in files_under(fixture.folder.path()) {
            assert!(
                !contains(&bytes, key.as_bytes()),
                "{} holds the key",
                path.display()
            );
        }
    };
    assert_not_on_disk(); // the database, its WAL and its shared memory
    fixture.database.close();
    assert_not_on_disk();
}

#[test]
fn saved_keys_are_bound_to_provider_and_url() {
    // Two providers of one preset at one URL differ only in their id. A key copied from one row
    // to the other does not open, and neither does a key whose row was moved to another URL.
    let fixture = Fixture::new();
    let repository = fixture.llm();
    let url = "http://llm.example:8080/v1";
    let (home_key, work_key) = (new_key(), new_key());
    let home = provider(
        FIRST_ID,
        "Home",
        ProviderKind::OpenaiCompatible,
        url,
        &home_key,
    );
    let work = provider(
        SECOND_ID,
        "Work",
        ProviderKind::OpenaiCompatible,
        url,
        &work_key,
    );
    block_on(repository.save(&SavedLlmSettings {
        providers: vec![home, work],
        tasks: BTreeMap::from([(LlmTask::Conversation, assignment(FIRST_ID, "gemma3"))]),
    }))
    .expect("saves");
    let home_sealed = fixture.sealed_key(FIRST_ID);
    let work_sealed = fixture.sealed_key(SECOND_ID);
    assert_eq!(
        fixture
            .database
            .secrets()
            .open(&home_sealed, &python_context(FIRST_ID, url)),
        Ok(home_key.clone())
    );

    let connection = fixture.inspect();
    connection
        .execute(
            "UPDATE llm_providers SET api_key = ?1 WHERE id = ?2",
            params![home_sealed, SECOND_ID],
        )
        .expect("copied");
    connection
        .execute(
            "UPDATE llm_providers SET base_url = 'https://evil.example/v1' WHERE id = ?1",
            [FIRST_ID],
        )
        .expect("moved");
    let (loaded, logs) = capture(|| block_on(repository.load()));

    let loaded = loaded.expect("loads").expect("something saved");
    assert_eq!(
        keys_by_id(&loaded),
        BTreeMap::from([(FIRST_ID, ""), (SECOND_ID, "")])
    );
    let errors = logs.at("ERROR");
    assert_eq!(errors.len(), 2, "one error per provider:\n{}", logs.text());
    assert!(
        errors
            .iter()
            .all(|line| line.contains("cannot be decrypted")),
        "{errors:?}"
    );
    for name in ["Home", "Work"] {
        assert_eq!(
            errors.iter().filter(|line| line.contains(name)).count(),
            1,
            "{name}: {errors:?}"
        );
    }
    assert_logs_hold_no_secret(&logs, &home_key, &home_sealed);
    assert_logs_hold_no_secret(&logs, &work_key, &work_sealed);
}

#[tokio::test]
async fn saving_replaces_everything() {
    let fixture = Fixture::new();
    let repository = fixture.llm();
    repository.save(&settings(&new_key())).await.expect("saves");

    repository.save(&only_local()).await.expect("saves");

    assert_eq!(repository.load().await.expect("loads"), Some(only_local()));
    assert_eq!(
        fixture.sealed_keys().into_keys().collect::<Vec<_>>(),
        [SECOND_ID]
    );
}

#[tokio::test]
async fn clear() {
    let fixture = Fixture::new();
    let repository = fixture.llm();
    repository.save(&settings(&new_key())).await.expect("saves");

    repository.clear().await.expect("clears");

    assert_eq!(repository.load().await.expect("loads"), None);
    let connection = fixture.inspect();
    assert_eq!(count(&connection, "llm_providers"), 0);
    assert_eq!(count(&connection, "llm_tasks"), 0);
}

#[test]
fn unknown_providers_are_skipped() {
    // A row whose preset this version does not know (written by a newer one) is skipped with a
    // warning; a task that used it is then dangling, and the domain drops it.
    let fixture = Fixture::new();
    let repository = fixture.llm();
    let saved = settings(&new_key());
    block_on(repository.save(&saved)).expect("saves");
    fixture
        .inspect()
        .execute(
            "UPDATE llm_providers SET kind = 'mistral' WHERE id = ?1",
            [FIRST_ID],
        )
        .expect("changed");

    let (loaded, logs) = capture(|| block_on(repository.load()));

    let loaded = loaded.expect("loads").expect("something saved");
    assert_eq!(ids(&loaded), [SECOND_ID]);
    assert_eq!(loaded.tasks, saved.tasks, "the repository keeps every task");
    let warnings = logs.at("WARN");
    assert_eq!(warnings.len(), 1, "{}", logs.text());
    assert!(
        warnings[0].contains("unknown kind") && warnings[0].contains("mistral"),
        "{}",
        warnings[0]
    );
}

#[tokio::test]
async fn a_saved_provider_of_an_unknown_kind_alone_is_still_something_saved() {
    // Python returns `None` only when both tables are empty, before it reads the rows: a row it
    // then skips still counts.
    let fixture = Fixture::new();
    fixture
        .inspect()
        .execute(
            "INSERT INTO llm_providers (id, position, name, kind, base_url) \
             VALUES (?1, 0, 'Mistral', 'mistral', 'https://api.mistral.example/v1')",
            [FIRST_ID],
        )
        .expect("inserted");

    assert_eq!(
        fixture.llm().load().await.expect("loads"),
        Some(SavedLlmSettings::default())
    );
}

#[tokio::test]
async fn notes_and_material_rows_need_no_migration() {
    // `llm_tasks` takes the new tasks as they are: their rows save and load back.
    let fixture = Fixture::new();
    let repository = fixture.llm();
    let mut with_new_tasks = settings(&new_key());
    with_new_tasks.tasks.extend([
        (LlmTask::Notes, assignment(FIRST_ID, "gemma-3-4b-it-q4")),
        (
            LlmTask::Material,
            assignment("environment", "gemma-3-12b-it"),
        ),
    ]);

    repository.save(&with_new_tasks).await.expect("saves");

    assert_eq!(
        repository.load().await.expect("loads"),
        Some(with_new_tasks)
    );
}

#[test]
fn a_task_this_version_does_not_know_is_skipped() {
    // A row written by a newer version, for a task this one does not have, is skipped with a
    // warning; the tasks this version knows, the new ones included, still load.
    let fixture = Fixture::new();
    let repository = fixture.llm();
    let mut saved = settings(&new_key());
    saved
        .tasks
        .insert(LlmTask::Material, assignment(FIRST_ID, "m"));
    block_on(repository.save(&saved)).expect("saves");
    fixture
        .inspect()
        .execute(
            "INSERT INTO llm_tasks (task, provider_id, model) VALUES ('quiz', ?1, 'm')",
            [FIRST_ID],
        )
        .expect("inserted");

    let (loaded, logs) = capture(|| block_on(repository.load()));

    let loaded = loaded.expect("loads").expect("something saved");
    assert_eq!(
        loaded.tasks.keys().copied().collect::<Vec<_>>(),
        [
            LlmTask::Conversation,
            LlmTask::Corrections,
            LlmTask::Material
        ]
    );
    let warnings = logs.at("WARN");
    assert_eq!(warnings.len(), 1, "{}", logs.text());
    assert!(
        warnings[0].contains("unknown task") && warnings[0].contains("quiz"),
        "{}",
        warnings[0]
    );
}

#[tokio::test]
async fn a_save_that_fails_halfway_keeps_the_previous_settings() {
    // `save` deletes every row, then writes the new ones. When a write fails after the deletes
    // (here two providers share an id), all of it is undone: the settings saved before load
    // back, keys included, and the error carries no key.
    let fixture = Fixture::new();
    let repository = fixture.llm();
    let (key, other_key) = (new_key(), new_key());
    repository.save(&settings(&key)).await.expect("saves");
    let twin = provider(
        FIRST_ID,
        "Twin",
        ProviderKind::Openai,
        OPENAI_URL,
        &other_key,
    );
    let mut broken = settings(&other_key);
    broken.providers.push(twin);
    broken.tasks.clear();

    let error = repository
        .save(&broken)
        .await
        .expect_err("two providers share an id");

    assert!(matches!(error, StorageError::Database(_)), "{error:?}");
    assert_eq!(
        repository.load().await.expect("loads"),
        Some(settings(&key))
    );
    assert!(
        !describe(&error).contains(&other_key),
        "{}",
        describe(&error)
    );
}

/// Saves `before` and `after` over and over while loading: every load is one save or the other.
/// Python holds the load between its two reads with a statement hook; without one, the overlap
/// comes from repetition, so a load split in two operations shows up as a mix sooner or later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_load_sees_one_save_or_the_other() {
    const ROUNDS: usize = 40;
    let fixture = Fixture::new();
    let repository = Arc::new(fixture.llm());
    let before = SavedLlmSettings {
        providers: vec![provider(
            FIRST_ID,
            "Ollama",
            ProviderKind::Ollama,
            "http://localhost:11434",
            "",
        )],
        tasks: BTreeMap::from([(LlmTask::Conversation, assignment(FIRST_ID, "qwen3"))]),
    };
    let after = SavedLlmSettings {
        providers: vec![provider(
            SECOND_ID,
            "Anthropic",
            ProviderKind::Anthropic,
            ANTHROPIC_URL,
            &new_key(),
        )],
        tasks: BTreeMap::from([(
            LlmTask::Conversation,
            assignment(SECOND_ID, "claude-sonnet-4-5"),
        )]),
    };
    repository.save(&before).await.expect("saves");

    for round in 0..ROUNDS {
        let saving = tokio::spawn({
            let (repository, before, after) =
                (Arc::clone(&repository), before.clone(), after.clone());
            async move {
                for saved in [&after, &before, &after] {
                    repository.save(saved).await?;
                }
                Ok::<_, StorageError>(())
            }
        });
        let loading = tokio::spawn({
            let repository = Arc::clone(&repository);
            async move {
                let mut loaded = Vec::new();
                for _ in 0..4 {
                    loaded.push(repository.load().await?);
                }
                Ok::<_, StorageError>(loaded)
            }
        });
        saving.await.expect("not cancelled").expect("saves");
        for loaded in loading.await.expect("not cancelled").expect("loads") {
            assert!(
                loaded.as_ref() == Some(&before) || loaded.as_ref() == Some(&after),
                "round {round}: a mix of two saves: {loaded:?}"
            );
        }
    }
    assert_eq!(repository.load().await.expect("loads"), Some(after));
}

// ---------------------------------------------------------------- an unreadable sealed key

/// The settings of [`settings`] after a change made to their file, loaded: the key reads back as
/// no key, with one error naming the provider and holding no secret.
fn reads_back_as_no_key(name: &str, change: impl FnOnce(&Fixture, &[u8]) -> Arc<Database>) {
    let fixture = Fixture::new();
    let key = new_key();
    block_on(fixture.llm().save(&settings(&key))).expect("saves");
    let sealed = fixture.sealed_key(SECOND_ID);
    let database = change(&fixture, &sealed);

    let (loaded, logs) =
        capture(|| block_on(SqlLlmConfigRepository::new(Arc::clone(&database)).load()));

    let loaded = loaded
        .unwrap_or_else(|error| panic!("{name}: {error}"))
        .unwrap_or_else(|| panic!("{name}: nothing saved"));
    let by_name = loaded
        .providers
        .iter()
        .map(|provider| (provider.name.as_str(), provider.api_key.expose()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        by_name,
        BTreeMap::from([("Anthropic", ""), ("Work proxy", "")]),
        "{name}"
    );
    assert_eq!(loaded.tasks, settings(&key).tasks, "{name}");
    let errors = logs.at("ERROR");
    assert_eq!(
        errors.len(),
        1,
        "{name}: one error, not {}:\n{}",
        errors.len(),
        logs.text()
    );
    assert!(errors[0].contains("Anthropic"), "{name}: {}", errors[0]);
    assert_logs_hold_no_secret(&logs, &key, &sealed);
}

fn set_api_key(fixture: &Fixture, value: &[u8]) {
    fixture
        .inspect()
        .execute(
            "UPDATE llm_providers SET api_key = ?1 WHERE id = ?2",
            params![value, SECOND_ID],
        )
        .expect("changed");
}

#[test]
fn an_unreadable_sealed_key_reads_back_as_no_key() {
    reads_back_as_no_key("another master key", |fixture, _| {
        fixture.database.close();
        open(&fixture.path, &other_master())
    });
    reads_back_as_no_key("a damaged value", |fixture, sealed| {
        let mut damaged = sealed.to_vec();
        *damaged.last_mut().expect("not empty") ^= 1;
        set_api_key(fixture, &damaged);
        Arc::clone(&fixture.database)
    });
    reads_back_as_no_key("a value cut short", |fixture, sealed| {
        set_api_key(fixture, &sealed[..20]);
        Arc::clone(&fixture.database)
    });
    reads_back_as_no_key("another version", |fixture, sealed| {
        set_api_key(fixture, &[&[2], &sealed[1..]].concat());
        Arc::clone(&fixture.database)
    });
    reads_back_as_no_key("a row whose id changed", |fixture, _| {
        fixture
            .inspect()
            .execute(
                "UPDATE llm_providers SET id = 'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee' WHERE id = ?1",
                [SECOND_ID],
            )
            .expect("changed");
        Arc::clone(&fixture.database)
    });
}

#[test]
fn a_key_stored_without_sealing_reads_back_as_no_key() {
    // Written past the api: the key itself, not sealed. It is never used, nor logged.
    let fixture = Fixture::new();
    let key = new_key();
    block_on(fixture.llm().save(&settings(""))).expect("saves");
    set_api_key(&fixture, key.as_bytes());

    let (loaded, logs) = capture(|| block_on(fixture.llm().load()));

    let loaded = loaded.expect("loads").expect("something saved");
    assert_eq!(
        keys_by_id(&loaded),
        BTreeMap::from([(FIRST_ID, ""), (SECOND_ID, "")])
    );
    assert_eq!(logs.at("ERROR").len(), 1, "{}", logs.text());
    assert_logs_hold_no_secret(&logs, &key, key.as_bytes());
}

#[test]
fn a_key_stored_as_text_or_a_number_reads_back_as_no_key() {
    // `api_key` is a BLOB column: text and numbers stay what they are. Python reads a text as it
    // reads an unsealed value (one error, no key) and crashes on a number; here a number is no
    // key either, with the same error.
    let key = new_key();
    for value in [
        SqlValue::Text(key.clone()),
        SqlValue::Integer(5),
        SqlValue::Real(0.5),
    ] {
        let fixture = Fixture::new();
        block_on(fixture.llm().save(&settings(""))).expect("saves");
        fixture
            .inspect()
            .execute(
                "UPDATE llm_providers SET api_key = ?1 WHERE id = ?2",
                params![value, SECOND_ID],
            )
            .expect("changed");

        let (loaded, logs) = capture(|| block_on(fixture.llm().load()));

        let loaded = loaded
            .unwrap_or_else(|error| panic!("{value:?}: {error}"))
            .expect("something saved");
        assert_eq!(
            keys_by_id(&loaded),
            BTreeMap::from([(FIRST_ID, ""), (SECOND_ID, "")]),
            "{value:?}"
        );
        let errors = logs.at("ERROR");
        assert_eq!(errors.len(), 1, "{value:?}:\n{}", logs.text());
        assert!(errors[0].contains("Anthropic"), "{}", errors[0]);
        assert_logs_hold_no_secret(&logs, &key, key.as_bytes());
    }
}

#[test]
fn a_kind_or_task_stored_as_bytes_is_skipped() {
    // Written past the api: bytes in a text column stay bytes. Python reads them as `bytes`,
    // which match no kind and no task, so the row is skipped with a warning like an unknown one
    // and the rest loads; the load does not fail.
    let fixture = Fixture::new();
    let repository = fixture.llm();
    let mut saved = settings(&new_key());
    saved
        .tasks
        .insert(LlmTask::Notes, assignment(FIRST_ID, "gemma-3-4b-it-q4"));
    block_on(repository.save(&saved)).expect("saves");
    let connection = fixture.inspect();
    connection
        .execute(
            "UPDATE llm_providers SET kind = CAST(kind AS BLOB) WHERE id = ?1",
            [FIRST_ID],
        )
        .expect("changed");
    connection
        .execute(
            "UPDATE llm_tasks SET task = CAST(task AS BLOB) WHERE task = 'notes'",
            [],
        )
        .expect("changed");
    assert_eq!(
        rows_as_json(
            &connection,
            "SELECT typeof(kind) FROM llm_providers WHERE id = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' \
             UNION ALL SELECT typeof(task) FROM llm_tasks WHERE CAST(task AS TEXT) = 'notes'",
        ),
        [json!(["blob"]), json!(["blob"])]
    );

    let (loaded, logs) = capture(|| block_on(repository.load()));

    let loaded = loaded.expect("loads").expect("something saved");
    assert_eq!(ids(&loaded), [SECOND_ID]);
    assert_eq!(
        loaded.tasks.keys().copied().collect::<Vec<_>>(),
        [LlmTask::Conversation, LlmTask::Corrections]
    );
    let warnings = logs.at("WARN");
    assert_eq!(warnings.len(), 2, "{}", logs.text());
    assert!(
        warnings.iter().any(|line| line.contains("unknown kind")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|line| line.contains("unknown task")),
        "{warnings:?}"
    );
}

// ---------------------------------------------------------------- learner profile

#[tokio::test]
async fn learner_profile_round_trip() {
    let fixture = Fixture::new();
    let repository = fixture.learner();
    assert_eq!(repository.load().await.expect("loads"), None);

    repository
        .save(&profile(CefrLevel::A2, ExplanationLanguage::English))
        .await
        .expect("saves");
    repository
        .save(&profile(CefrLevel::C1, ExplanationLanguage::Native))
        .await
        .expect("saves");

    assert_eq!(
        repository.load().await.expect("loads"),
        Some(profile(CefrLevel::C1, ExplanationLanguage::Native))
    );
    // Every save updates the single row.
    let rows = rows_as_json(
        &fixture.inspect(),
        "SELECT id, level, explanations FROM learner_profile",
    );
    assert_eq!(rows, [json!([1, "C1", "native"])]);
}

#[test]
fn an_unreadable_learner_profile_falls_back() {
    // A row this version cannot read (written past the api, or by a newer version) reads as
    // not saved, with a warning, so the environment's profile applies. The next save repairs it.
    // A number in these text columns is stored as text; bytes stay bytes, which Python reads as
    // `bytes` and refuses too.
    for (column, value) in [
        ("level", SqlValue::from("Z9".to_owned())),
        ("level", SqlValue::from("c1".to_owned())),
        ("level", SqlValue::from(String::new())),
        ("level", SqlValue::Integer(1)),
        ("level", SqlValue::Blob(b"C1".to_vec())),
        ("explanations", SqlValue::from("french".to_owned())),
        ("explanations", SqlValue::from("Native".to_owned())),
        ("explanations", SqlValue::Blob(b"native".to_vec())),
    ] {
        let fixture = Fixture::new();
        let repository = fixture.learner();
        block_on(repository.save(&profile(CefrLevel::B1, ExplanationLanguage::Native)))
            .expect("saves");
        fixture
            .inspect()
            .execute(
                &format!("UPDATE learner_profile SET {column} = ?1"),
                [&value],
            )
            .expect("changed");

        let (loaded, logs) = capture(|| block_on(repository.load()));

        assert_eq!(loaded.expect("loads"), None, "{column} = {value:?}");
        let warnings = logs.at("WARN");
        assert_eq!(warnings.len(), 1, "{column} = {value:?}:\n{}", logs.text());
        assert!(warnings[0].contains("learner profile"), "{}", warnings[0]);
        let repaired = profile(CefrLevel::A1, ExplanationLanguage::English);
        block_on(repository.save(&repaired)).expect("saves");
        assert_eq!(block_on(repository.load()).expect("loads"), Some(repaired));
    }
}

// ---------------------------------------------------------------- saves that overlap

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_saves_at_once_both_complete() {
    const ROUNDS: usize = 20;
    let fixture = Fixture::new();
    let llm = Arc::new(fixture.llm());
    let learner = Arc::new(fixture.learner());
    let first = settings(&new_key());
    let second = only_local();

    for round in 0..ROUNDS {
        let level = LEVELS[round % LEVELS.len()];
        let saves = [
            // Two saves of the same table: either may land last.
            tokio::spawn({
                let (llm, first) = (Arc::clone(&llm), first.clone());
                async move { llm.save(&first).await }
            }),
            tokio::spawn({
                let (llm, second) = (Arc::clone(&llm), second.clone());
                async move { llm.save(&second).await }
            }),
            // A save of another table at the same time: it lands too.
            tokio::spawn({
                let learner = Arc::clone(&learner);
                async move {
                    learner
                        .save(&profile(level, ExplanationLanguage::Native))
                        .await
                }
            }),
        ];
        for save in saves {
            save.await
                .expect("not cancelled")
                .unwrap_or_else(|error| panic!("round {round}: {error}"));
        }

        let loaded = llm.load().await.expect("loads");
        assert!(
            loaded.as_ref() == Some(&first) || loaded.as_ref() == Some(&second),
            "round {round}: {loaded:?}"
        );
        assert_eq!(
            learner.load().await.expect("loads"),
            Some(profile(level, ExplanationLanguage::Native)),
            "round {round}"
        );
    }
}

/// Another connection on the file (another process) holds the write lock while a save starts:
/// the save waits for it instead of failing with "database is locked", and both writes land.
/// Python pauses one of its own saves at its write instead; here, the api's saves take turns on
/// its single connection, so the other writer is outside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_that_another_commits_under_waits_instead_of_failing() {
    let fixture = Fixture::new();
    let llm = Arc::new(fixture.llm());
    let learner = Arc::new(fixture.learner());
    learner
        .save(&profile(CefrLevel::A2, ExplanationLanguage::English))
        .await
        .expect("saves");

    // The learner's save, while the other connection writes a task.
    let mut other = fixture.inspect();
    let transaction = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("the write lock");
    transaction
        .execute(
            "INSERT INTO llm_tasks (task, provider_id, model) \
             VALUES ('conversation', 'environment', 'gemma-3-12b-it')",
            [],
        )
        .expect("written");
    let saving = tokio::spawn({
        let learner = Arc::clone(&learner);
        async move {
            learner
                .save(&profile(CefrLevel::C1, ExplanationLanguage::Native))
                .await
        }
    });
    pause(HOLD).await;
    transaction.commit().expect("committed");
    saving
        .await
        .expect("not cancelled")
        .expect("the save waited for the other connection");

    assert_eq!(
        learner.load().await.expect("loads"),
        Some(profile(CefrLevel::C1, ExplanationLanguage::Native))
    );
    let on_environment = SavedLlmSettings {
        providers: Vec::new(),
        tasks: BTreeMap::from([(
            LlmTask::Conversation,
            assignment("environment", "gemma-3-12b-it"),
        )]),
    };
    assert_eq!(llm.load().await.expect("loads"), Some(on_environment));

    // The LLM settings' save, while the other connection writes the profile.
    let transaction = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("the write lock");
    transaction
        .execute("UPDATE learner_profile SET level = 'B2'", [])
        .expect("written");
    let saving = tokio::spawn({
        let llm = Arc::clone(&llm);
        async move { llm.save(&only_local()).await }
    });
    pause(HOLD).await;
    transaction.commit().expect("committed");
    saving
        .await
        .expect("not cancelled")
        .expect("the save waited for the other connection");

    assert_eq!(llm.load().await.expect("loads"), Some(only_local()));
    assert_eq!(
        learner.load().await.expect("loads"),
        Some(profile(CefrLevel::B2, ExplanationLanguage::Native))
    );
}

// ---------------------------------------------------------------- notebook settings

/// What the repository logs, with a warning, for a row it cannot read (Python's text).
const UNREADABLE_NOTEBOOK: &str = "Ignoring unreadable saved notebook settings";

fn notebook_settings(folder: Option<&str>, auto_material: bool) -> NotebookSettings {
    NotebookSettings {
        folder: folder.map(str::to_owned),
        auto_material,
    }
}

#[tokio::test]
async fn notebook_settings_round_trip() {
    // Nothing saved: `None`, and `VT_NOTES_DIR` applies. Every save updates the single row, a
    // folder of `None` included (back to `VT_NOTES_DIR`), and the longest folder, 1024 characters
    // of two bytes and more, round-trips.
    let fixture = Fixture::new();
    let repository = fixture.notebook();
    assert_eq!(repository.load().await.expect("loads"), None);

    let first = notebook_settings(Some("/x"), true);
    repository.save(&first).await.expect("saves");
    assert_eq!(repository.load().await.expect("loads"), Some(first));

    let back = notebook_settings(None, false);
    repository.save(&back).await.expect("saves");
    assert_eq!(repository.load().await.expect("loads"), Some(back));

    let parent = "/home/learner/Inglés/";
    let longest = format!("{parent}{}", "ñ".repeat(1024 - parent.chars().count()));
    let longest = notebook_settings(Some(&longest), true);
    repository.save(&longest).await.expect("saves");
    assert_eq!(repository.load().await.expect("loads"), Some(longest));

    let ids = rows_as_json(&fixture.inspect(), "SELECT id FROM notebook_settings");
    assert_eq!(ids, [json!([1])]);
}

#[test]
fn the_notebook_settings_table() {
    // A single row (`id = 1`): the folder (`NULL` for `VT_NOTES_DIR`, at most 1024 characters) and
    // Automatic material, off unless saved on.
    let fixture = Fixture::new();
    let connection = fixture.inspect();
    let columns = rows_as_json(
        &connection,
        "SELECT name, type, \"notnull\" FROM pragma_table_info('notebook_settings')",
    );

    assert_eq!(
        columns,
        [
            json!(["id", "INTEGER", 1]),
            json!(["folder", "VARCHAR(1024)", 0]),
            json!(["auto_material", "BOOLEAN", 1]),
            json!(["updated_at", "DATETIME", 1]),
        ]
    );
    let refused = connection.execute(
        "INSERT INTO notebook_settings (id, auto_material) VALUES (2, 1)",
        [],
    );
    assert!(refused.is_err(), "a second row is refused");
}

#[tokio::test]
async fn a_notebook_settings_row_without_automatic_material_reads_it_as_off() {
    // `auto_material` defaults to false in the database itself, so a row written without it (by
    // hand, or by a later revision's downgrade) means "only what you ask for".
    let fixture = Fixture::new();
    fixture
        .inspect()
        .execute("INSERT INTO notebook_settings (id) VALUES (1)", [])
        .expect("inserted");

    let saved = fixture.notebook().load().await.expect("loads");

    assert_eq!(saved, Some(notebook_settings(None, false)));
}

#[test]
fn unreadable_notebook_settings_fall_back() {
    // A folder longer than 1024 characters, written past the api (SQLite does not enforce a
    // `VARCHAR` length): the settings read as not saved, so `VT_NOTES_DIR` applies and Automatic
    // material is off, with a warning. The next save from Settings repairs the row.
    let fixture = Fixture::new();
    let repository = fixture.notebook();
    block_on(repository.save(&notebook_settings(Some("/home/learner/notes"), true)))
        .expect("saves");
    fixture
        .inspect()
        .execute(
            "UPDATE notebook_settings SET folder = ?1",
            [format!("/{}", "x".repeat(1024))],
        )
        .expect("changed");

    let (loaded, logs) = capture(|| block_on(repository.load()));

    assert_eq!(loaded.expect("loads"), None);
    let warnings = logs.at("WARN");
    assert_eq!(warnings.len(), 1, "{}", logs.text());
    assert!(warnings[0].contains(UNREADABLE_NOTEBOOK), "{}", warnings[0]);
    assert!(
        warnings[0].contains("vt_api::adapters::sql::notebook_settings"),
        "{}",
        warnings[0]
    );
    let repaired = notebook_settings(Some("/media/usb/English"), false);
    block_on(repository.save(&repaired)).expect("saves");
    assert_eq!(block_on(repository.load()).expect("loads"), Some(repaired));
}

#[test]
fn notebook_settings_read_stored_values_as_python_does() {
    // A row changed past the api, column by column, after a save of `/home/learner/notes` with
    // Automatic material on: what Python's repository loaded (`None`: unreadable, with a warning).
    let notes = Some("/home/learner/notes");
    let cases: [(&str, &str, Option<NotebookSettings>); 22] = [
        ("folder", "''", Some(notebook_settings(None, true))),
        ("folder", "'   '", Some(notebook_settings(None, true))),
        (
            "folder",
            "' /x '",
            Some(notebook_settings(Some("/x"), true)),
        ),
        ("folder", "42", Some(notebook_settings(Some("42"), true))),
        ("folder", "4.5", Some(notebook_settings(Some("4.5"), true))),
        (
            "folder",
            "x'2f78'",
            Some(notebook_settings(Some("/x"), true)),
        ),
        ("folder", "x'ff'", None),
        ("folder", "NULL", Some(notebook_settings(None, true))),
        (
            "folder",
            "'/' || replace(hex(zeroblob(1023)), '00', 'x')",
            Some(notebook_settings(
                Some(&format!("/{}", "x".repeat(1023))),
                true,
            )),
        ),
        ("auto_material", "0", Some(notebook_settings(notes, false))),
        ("auto_material", "1", Some(notebook_settings(notes, true))),
        ("auto_material", "2", Some(notebook_settings(notes, true))),
        ("auto_material", "-1", Some(notebook_settings(notes, true))),
        ("auto_material", "0.5", Some(notebook_settings(notes, true))),
        (
            "auto_material",
            "'0'",
            Some(notebook_settings(notes, false)),
        ),
        ("auto_material", "'1'", Some(notebook_settings(notes, true))),
        (
            "auto_material",
            "'true'",
            Some(notebook_settings(notes, true)),
        ),
        ("auto_material", "''", Some(notebook_settings(notes, false))),
        (
            "auto_material",
            "'false'",
            Some(notebook_settings(notes, true)),
        ),
        (
            "auto_material",
            "x'00'",
            Some(notebook_settings(notes, true)),
        ),
        (
            "auto_material",
            "x''",
            Some(notebook_settings(notes, false)),
        ),
        (
            "auto_material",
            "'no'",
            Some(notebook_settings(notes, true)),
        ),
    ];
    for (column, value, expected) in cases {
        let fixture = Fixture::new();
        let repository = fixture.notebook();
        block_on(repository.save(&notebook_settings(notes, true))).expect("saves");
        fixture
            .inspect()
            .execute(
                &format!("UPDATE notebook_settings SET {column} = {value}"),
                [],
            )
            .unwrap_or_else(|error| panic!("{column} = {value}: {error}"));

        let (loaded, logs) = capture(|| block_on(repository.load()));

        let unreadable = expected.is_none();
        assert_eq!(loaded.expect("loads"), expected, "{column} = {value}");
        assert_eq!(
            logs.at("WARN").len(),
            usize::from(unreadable),
            "{column} = {value}:\n{}",
            logs.text()
        );
    }
}

#[test]
fn a_notebook_folder_that_is_not_utf8_text_fails_the_load() {
    // Text that is not UTF-8 in the folder column: Python's driver failed as it read the row, so
    // the load fails (it is not "nothing saved").
    let fixture = Fixture::new();
    let repository = fixture.notebook();
    block_on(repository.save(&notebook_settings(Some("/home/learner/notes"), true)))
        .expect("saves");
    fixture
        .inspect()
        .execute(
            "UPDATE notebook_settings SET folder = CAST(x'2fff' AS TEXT)",
            [],
        )
        .expect("changed");

    let loaded = block_on(repository.load());

    assert!(loaded.is_err(), "loaded {loaded:?}");
}

/// Another connection holds the write lock while the notebook settings are saved: the save waits
/// for it instead of failing with "database is locked", and both writes land.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_notebook_settings_save_that_another_commits_under_waits_instead_of_failing() {
    let fixture = Fixture::new();
    let notebook = Arc::new(fixture.notebook());
    let learner = fixture.learner();
    notebook
        .save(&notebook_settings(Some("/home/learner/notes"), false))
        .await
        .expect("saves");
    learner
        .save(&profile(CefrLevel::A2, ExplanationLanguage::English))
        .await
        .expect("saves");

    let mut other = fixture.inspect();
    let transaction = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("the write lock");
    transaction
        .execute("UPDATE learner_profile SET level = 'B2'", [])
        .expect("written");
    let new_notebook = notebook_settings(Some("/media/usb/English"), true);
    let saving = tokio::spawn({
        let (notebook, new_notebook) = (Arc::clone(&notebook), new_notebook.clone());
        async move { notebook.save(&new_notebook).await }
    });
    pause(HOLD).await;
    transaction.commit().expect("committed");
    saving
        .await
        .expect("not cancelled")
        .expect("the save waited for the other connection");

    assert_eq!(notebook.load().await.expect("loads"), Some(new_notebook));
    assert_eq!(
        learner.load().await.expect("loads"),
        Some(profile(CefrLevel::B2, ExplanationLanguage::English))
    );
}

// ---------------------------------------------------------------- one operation at a time

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn database_work_never_overlaps() {
    // While one operation holds the connection, no other runs, however many come at once; all
    // of them still succeed.
    const OPERATIONS: usize = 16;
    let fixture = Fixture::new();
    let in_use = Arc::new(AtomicUsize::new(0));
    let most_in_use = Arc::new(AtomicUsize::new(0));
    let mut runs = Vec::new();
    for _ in 0..OPERATIONS {
        let (database, in_use, most_in_use) = (
            Arc::clone(&fixture.database),
            Arc::clone(&in_use),
            Arc::clone(&most_in_use),
        );
        runs.push(tokio::spawn(async move {
            database
                .run(move |connection| {
                    let now = in_use.fetch_add(1, Ordering::SeqCst) + 1;
                    most_in_use.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(5));
                    let one = connection.query_row("SELECT 1", [], |row| row.get::<_, i64>(0));
                    in_use.fetch_sub(1, Ordering::SeqCst);
                    one
                })
                .await
        }));
    }
    let llm = Arc::new(fixture.llm());
    let learner = Arc::new(fixture.learner());
    let mut work = Vec::new();
    for level in LEVELS {
        let (llm, learner) = (Arc::clone(&llm), Arc::clone(&learner));
        work.push(tokio::spawn(async move {
            llm.load().await?;
            llm.save(&settings(&new_key())).await?;
            learner.load().await?;
            learner
                .save(&profile(level, ExplanationLanguage::Native))
                .await?;
            llm.clear().await
        }));
    }

    for run in runs {
        assert_eq!(run.await.expect("not cancelled").expect("runs"), 1);
    }
    for done in work {
        done.await.expect("not cancelled").expect("succeeds");
    }
    let most = most_in_use.load(Ordering::SeqCst);
    assert_eq!(most, 1, "{most} operations used the connection at once");
}

#[tokio::test]
async fn a_failing_statement_is_a_database_error() {
    let fixture = Fixture::new();

    let outcome = fixture
        .database
        .run(|connection| connection.execute("INSERT INTO nowhere VALUES (1)", []))
        .await;

    assert!(
        matches!(outcome, Err(StorageError::Database(_))),
        "{outcome:?}"
    );
    let one = fixture
        .database
        .run(|connection| connection.query_row("SELECT 1", [], |row| row.get::<_, i64>(0)))
        .await;
    assert_eq!(one.expect("the next operation runs"), 1);
}

#[tokio::test]
async fn an_operation_that_panics_is_interrupted_and_the_next_one_runs() {
    let fixture = Fixture::new();

    let outcome = fixture
        .database
        .run(|_connection| -> rusqlite::Result<()> {
            panic!("an operation that panics, on purpose")
        })
        .await;

    assert!(
        matches!(outcome, Err(StorageError::Interrupted(_))),
        "{outcome:?}"
    );
    // The connection outlives the thread: the next operations run.
    let one = fixture
        .database
        .run(|connection| connection.query_row("SELECT 1", [], |row| row.get::<_, i64>(0)))
        .await;
    assert_eq!(one.expect("the next operation runs"), 1);
    let learner = fixture.learner();
    let saved = profile(CefrLevel::B2, ExplanationLanguage::English);
    learner.save(&saved).await.expect("saves");
    assert_eq!(learner.load().await.expect("loads"), Some(saved));
}

/// Runs `operation`, which begins a transaction by hand and does not end it, then checks that it
/// left nothing behind once it returned: another connection can write at once (no lock kept),
/// its half-written row is gone (rolled back, not committed), and the next save runs.
async fn leaves_nothing_behind(
    name: &str,
    expected: fn(&Result<(), StorageError>) -> bool,
    operation: impl FnOnce(&mut Connection) -> rusqlite::Result<()> + Send + 'static,
) {
    let fixture = Fixture::new();

    let outcome = fixture.database.run(operation).await;

    assert!(expected(&outcome), "{name}: {outcome:?}");
    let other = fixture.inspect();
    other.busy_timeout(Duration::ZERO).expect("no waiting");
    other
        .execute(
            "INSERT INTO learner_profile (id, level, explanations) VALUES (1, 'C2', 'english')",
            [],
        )
        .unwrap_or_else(|error| panic!("{name}: another connection cannot write: {error}"));
    assert_eq!(
        fixture.llm().load().await.expect("loads"),
        None,
        "{name}: the half-written row stayed"
    );
    let learner = fixture.learner();
    let saved = profile(CefrLevel::C1, ExplanationLanguage::Native);
    learner
        .save(&saved)
        .await
        .unwrap_or_else(|error| panic!("{name}: the next save fails: {error}"));
    assert_eq!(learner.load().await.expect("loads"), Some(saved), "{name}");
}

#[tokio::test]
async fn an_operation_that_leaves_a_transaction_open_does_not_block_the_next() {
    // Python's sessions give their connection back to the pool, which rolls back whatever an
    // operation left open. Every operation here starts as clean.
    const HALF_WRITTEN: &str = "BEGIN IMMEDIATE; INSERT INTO llm_tasks (task, provider_id, model) \
                                VALUES ('notes', 'environment', 'half-written');";
    leaves_nothing_behind(
        "an operation that fails inside its transaction",
        |outcome| matches!(outcome, Err(StorageError::Database(_))),
        |connection| {
            connection.execute_batch(HALF_WRITTEN)?;
            connection
                .execute("INSERT INTO nowhere VALUES (1)", [])
                .map(|_| ())
        },
    )
    .await;
    leaves_nothing_behind(
        "an operation that panics inside its transaction",
        |outcome| matches!(outcome, Err(StorageError::Interrupted(_))),
        |connection| {
            connection.execute_batch(HALF_WRITTEN)?;
            panic!("an operation that panics inside its transaction, on purpose")
        },
    )
    .await;
}

// ---------------------------------------------------------------- closing

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_waits_for_the_operation_in_progress() {
    // The api shuts down (or the desktop window closes) while an operation still runs on its
    // blocking thread. `close()` waits for it: the operation keeps a working connection until it
    // ends, and only then does `close()` return.
    let fixture = Fixture::new();
    let (inside, inside_seen) = mpsc::channel();
    let (go_on, going_on) = mpsc::channel::<()>();
    let operation = tokio::spawn({
        let database = Arc::clone(&fixture.database);
        async move {
            database
                .run(move |connection| {
                    let first = connection.query_row("SELECT 1", [], |row| row.get::<_, i64>(0))?;
                    inside.send(()).expect("the test waits");
                    going_on.recv_timeout(WAIT).expect("the test lets it go on");
                    let second =
                        connection.query_row("SELECT 2", [], |row| row.get::<_, i64>(0))?;
                    Ok((first, second))
                })
                .await
        }
    });
    inside_seen
        .recv_timeout(WAIT)
        .expect("the operation started");

    let closer = std::thread::spawn({
        let database = Arc::clone(&fixture.database);
        move || database.close()
    });
    std::thread::sleep(HOLD);
    assert!(
        !closer.is_finished(),
        "close() returned while an operation was still using the connection"
    );
    go_on.send(()).expect("the operation waits");
    wait_until("close() returns once the operation ends", || {
        closer.is_finished()
    });
    closer.join().expect("close() does not panic");

    assert_eq!(
        operation
            .await
            .expect("not cancelled")
            .expect("the operation finished"),
        (1, 2)
    );
    let after = fixture
        .database
        .run(|connection| connection.query_row("SELECT 1", [], |row| row.get::<_, i64>(0)))
        .await;
    assert!(matches!(after, Err(StorageError::Closed)), "{after:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_at_shutdown_waits_for_a_load_in_a_worker_thread() {
    // As at the api's shutdown: a load runs on a blocking thread, and the runtime's thread closes
    // the database. `close()` returns only once the load has ended, and the load still gets the
    // saved profile. (A repository's load cannot be paused from outside: `run` stands in for it.)
    let fixture = Fixture::new();
    fixture
        .learner()
        .save(&profile(CefrLevel::C1, ExplanationLanguage::Native))
        .await
        .expect("saves");
    let (begun, begun_seen) = mpsc::channel();
    let ended = Arc::new(AtomicBool::new(false));
    let loading = tokio::spawn({
        let (database, ended) = (Arc::clone(&fixture.database), Arc::clone(&ended));
        async move {
            database
                .run(move |connection| {
                    begun.send(()).expect("the test waits");
                    std::thread::sleep(HOLD);
                    let row = connection.query_row(
                        "SELECT level, explanations FROM learner_profile",
                        [],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )?;
                    ended.store(true, Ordering::SeqCst);
                    Ok(row)
                })
                .await
        }
    });
    begun_seen.recv_timeout(WAIT).expect("the load started");

    fixture.database.close();

    assert!(
        ended.load(Ordering::SeqCst),
        "close() returned while a load was still using the connection"
    );
    assert_eq!(
        loading
            .await
            .expect("not cancelled")
            .expect("the load finished"),
        ("C1".to_owned(), "native".to_owned())
    );
    let after = fixture.learner().load().await;
    assert!(matches!(after, Err(StorageError::Closed)), "{after:?}");
}

#[tokio::test]
async fn a_closed_database_refuses_every_operation() {
    let fixture = Fixture::new();
    let key = new_key();
    fixture.llm().save(&settings(&key)).await.expect("saves");

    fixture.database.close();
    fixture.database.close(); // closing again changes nothing

    let (llm, learner) = (fixture.llm(), fixture.learner());
    let saved = profile(CefrLevel::A1, ExplanationLanguage::English);
    let outcomes = [
        ("llm load", llm.load().await.map(|_| ())),
        ("llm save", llm.save(&only_local()).await),
        ("llm clear", llm.clear().await),
        ("learner load", learner.load().await.map(|_| ())),
        ("learner save", learner.save(&saved).await),
        ("run", fixture.database.run(|_connection| Ok(())).await),
    ];
    for (operation, outcome) in outcomes {
        assert!(
            matches!(outcome, Err(StorageError::Closed)),
            "{operation}: {outcome:?}"
        );
    }
    // Nothing was lost: opened again, the settings are there.
    let reopened = open(&fixture.path, &master());
    assert_eq!(
        SqlLlmConfigRepository::new(reopened)
            .load()
            .await
            .expect("loads"),
        Some(settings(&key))
    );
}
