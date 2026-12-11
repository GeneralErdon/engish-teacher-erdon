//! `vt_api::adapters::sql::speech_settings` stores the speech settings as the Python api did
//! (`services/api/src/vt_api/adapters/sql/speech_settings.py`): the single row of
//! `speech_settings`, read back as `None` when it no longer validates as `SpeechSettings`.
//!
//! The first tests translate the speech-settings cases of `tests/unit/test_sql_storage.py` and
//! keep their names. Python's migration test becomes a row written without the two engine
//! columns: Rust has one migration, at Python's revision 0005, whose defaults do what revision
//! 0003 did. The saves that overlap follow `sql_storage.rs`: another connection on the file holds
//! the write lock, since the api's own operations take turns on its single connection.
//!
//! The rest compare with `tests/golden/speech_store.json`, recorded from the Python api by
//! `tests/golden/record_speech_store.py`: the row Python's saves leave, and what Python's
//! repository loads once one column is changed past it (out of range, of another type, or of a
//! type pydantic refuses). Python reads some changed rows that look broken: a blob of digits, a
//! number in a text column, `1_20`, digits after a no-break space. The golden says which. Text that
//! is not UTF-8 is another matter: Python's driver fails as it reads the row, so the load fails.
//!
//! Every test works on a real file in a temporary folder, never `:memory:`. Logs are captured on
//! the calling thread (`capture`), where the repository warns about a row it cannot read.

mod support;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::types::{Type, Value as SqlValue, ValueRef};
use rusqlite::{Connection, TransactionBehavior, params_from_iter};
use serde::Deserialize;
use serde_json::Value;
use tempfile::TempDir;
use vt_api::adapters::secret_key::{KeySource, MasterKey};
use vt_api::adapters::sql::database::{Database, open_database};
use vt_api::adapters::sql::learner_profile::SqlLearnerProfileRepository;
use vt_api::adapters::sql::speech_settings::SqlSpeechSettingsRepository;
use vt_api::domain::speech::DEFAULT_GPU_MODEL;
use vt_api::ports::StorageError;
use vt_api::ports::learner::LearnerProfileRepository;
use vt_api::ports::speech::SpeechSettingsRepository;
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfile};
use vt_contracts::speech::{SpeechSettings, SttEngine};

const GOLDEN: &str = include_str!("golden/speech_store.json");

const DATABASE_FILE: &str = "voice-tutor.db";

/// What the repository logs, with a warning, for a row it cannot read (Python's text).
const UNREADABLE: &str = "unreadable saved speech settings";

const LEVELS: [CefrLevel; 5] = [
    CefrLevel::A1,
    CefrLevel::A2,
    CefrLevel::B1,
    CefrLevel::B2,
    CefrLevel::C1,
];

/// How long another connection holds the write lock while a save is expected to wait for it.
const HOLD: Duration = Duration::from_millis(400);

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    /// Saved one after the other: the last one is what the row holds.
    saves: Vec<GoldenSettings>,
    /// `[column, typeof, value]` in the table's order; `updated_at` by its type only.
    row: Vec<(String, String, Value)>,
    stored: Vec<StoredCase>,
    undecodable: Vec<UndecodableCase>,
}

/// A column given text that is not UTF-8, and what Python's load raised.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UndecodableCase {
    column: String,
    raised: String,
}

/// Settings field by field, `tts_speed` as its `repr`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GoldenSettings {
    stt_model: String,
    stt_engine: SttEngine,
    stt_gpu_model: String,
    tts_model: String,
    tts_voice: String,
    tts_speed: String,
    max_turn_s: i64,
}

impl GoldenSettings {
    fn settings(&self) -> SpeechSettings {
        SpeechSettings {
            stt_model: self.stt_model.clone(),
            stt_engine: self.stt_engine,
            stt_gpu_model: self.stt_gpu_model.clone(),
            tts_model: self.tts_model.clone(),
            tts_voice: self.tts_voice.clone(),
            tts_speed: float(&self.tts_speed),
            max_turn_s: self.max_turn_s,
        }
    }
}

/// A value bound to the `UPDATE`: a real as its `repr`, a blob in hex.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum GoldenValue {
    Integer(i64),
    Real(String),
    Text(String),
    Blob(String),
}

impl GoldenValue {
    fn sql(&self) -> SqlValue {
        match self {
            GoldenValue::Integer(number) => SqlValue::Integer(*number),
            GoldenValue::Real(repr) => SqlValue::Real(float(repr)),
            GoldenValue::Text(text) => SqlValue::Text(text.clone()),
            GoldenValue::Blob(hex) => SqlValue::Blob(unhex(hex)),
        }
    }
}

/// One column of Python's first saved settings, changed past the repository.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredCase {
    column: String,
    value: GoldenValue,
    /// `[typeof, value]`: what SQLite kept, after the column's affinity.
    stored: (String, Value),
    /// What Python's repository loaded; `None` when pydantic refused the row.
    loaded: Option<GoldenSettings>,
}

impl StoredCase {
    fn describe(&self) -> String {
        format!("{} = {:?}", self.column, self.value)
    }
}

fn golden() -> Golden {
    serde_json::from_str(GOLDEN).expect("tests/golden/speech_store.json matches its recorder")
}

// ---------------------------------------------------------------- values as SQLite holds them

/// A value as SQLite holds it; a real by its bits.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cell {
    Null,
    Integer(i64),
    Real(u64),
    Text(String),
    Blob(Vec<u8>),
}

impl Cell {
    /// From the golden: `typeof` and the value as the recorder writes it.
    fn recorded(kind: &str, value: &Value) -> Self {
        let text = || {
            value
                .as_str()
                .unwrap_or_else(|| panic!("{value} is not a string"))
        };
        match kind {
            "null" => Cell::Null,
            "integer" => Cell::Integer(value.as_i64().expect("an integer")),
            "real" => Cell::Real(float(text()).to_bits()),
            "text" => Cell::Text(text().to_owned()),
            "blob" => Cell::Blob(unhex(text())),
            other => panic!("typeof {other}?"),
        }
    }

    fn read(value: ValueRef<'_>) -> Self {
        match value {
            ValueRef::Null => Cell::Null,
            ValueRef::Integer(number) => Cell::Integer(number),
            ValueRef::Real(number) => Cell::Real(number.to_bits()),
            ValueRef::Text(text) => Cell::Text(String::from_utf8(text.to_vec()).expect("UTF-8")),
            ValueRef::Blob(bytes) => Cell::Blob(bytes.to_vec()),
        }
    }

    fn sql(&self) -> SqlValue {
        match self {
            Cell::Null => SqlValue::Null,
            Cell::Integer(number) => SqlValue::Integer(*number),
            Cell::Real(bits) => SqlValue::Real(f64::from_bits(*bits)),
            Cell::Text(text) => SqlValue::Text(text.clone()),
            Cell::Blob(bytes) => SqlValue::Blob(bytes.clone()),
        }
    }
}

/// SQLite's `typeof`.
fn type_name(kind: Type) -> &'static str {
    match kind {
        Type::Null => "null",
        Type::Integer => "integer",
        Type::Real => "real",
        Type::Text => "text",
        Type::Blob => "blob",
    }
}

/// A column of a row: its name, its `typeof`, and its value (`None` for `updated_at`, whose
/// value is the time of the save).
type Column = (String, String, Option<Cell>);

/// Every row of `speech_settings`, column by column in the table's order.
fn rows_of(connection: &Connection) -> Vec<Vec<Column>> {
    let mut statement = connection
        .prepare("SELECT * FROM speech_settings ORDER BY id")
        .expect("speech_settings exists");
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    statement
        .query_map([], |row| {
            names
                .iter()
                .enumerate()
                .map(|(at, name)| -> rusqlite::Result<Column> {
                    let value = row.get_ref(at)?;
                    let cell = (name != "updated_at").then(|| Cell::read(value));
                    Ok((name.clone(), type_name(value.data_type()).to_owned(), cell))
                })
                .collect::<rusqlite::Result<Vec<Column>>>()
        })
        .expect("the query runs")
        .collect::<Result<_, _>>()
        .expect("the rows read")
}

/// The golden's row, in the terms of [`rows_of`].
fn golden_row(golden: &Golden) -> Vec<Column> {
    golden
        .row
        .iter()
        .map(|(name, kind, value)| {
            let cell = (name != "updated_at").then(|| Cell::recorded(kind, value));
            (name.clone(), kind.clone(), cell)
        })
        .collect()
}

// ---------------------------------------------------------------- helpers

/// A float as the golden writes it: Python's `repr`, which parses back to the same bits.
fn float(repr: &str) -> f64 {
    repr.parse()
        .unwrap_or_else(|error| panic!("{repr:?} is not a float: {error}"))
}

fn unhex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "odd hex {text:?}");
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

fn master() -> MasterKey {
    MasterKey {
        value: [0x11; 32],
        source: KeySource::Environment,
        location: "VT_SECRET_KEY".to_owned(),
    }
}

/// A fresh database, migrated, in a temporary folder.
struct Fixture {
    _folder: TempDir,
    path: PathBuf,
    database: Arc<Database>,
}

impl Fixture {
    fn new() -> Self {
        let folder = TempDir::new().expect("a temporary folder");
        let path = folder.path().join(DATABASE_FILE);
        let database = open_database(&format!("sqlite:///{}", path.display()), &master())
            .unwrap_or_else(|error| panic!("{} does not open: {error}", path.display()));
        Self {
            _folder: folder,
            path,
            database,
        }
    }

    fn speech(&self) -> SqlSpeechSettingsRepository {
        SqlSpeechSettingsRepository::new(Arc::clone(&self.database))
    }

    fn learner(&self) -> SqlLearnerProfileRepository {
        SqlLearnerProfileRepository::new(Arc::clone(&self.database))
    }

    /// Another connection on the file, to look at it or change it past the repository.
    fn inspect(&self) -> Connection {
        Connection::open(&self.path).expect("the file opens")
    }
}

/// Python's `_speech_settings()`: Speaches, with the default GPU model kept for later.
fn speech_settings() -> SpeechSettings {
    SpeechSettings {
        stt_model: "Systran/faster-distil-whisper-small.en".to_owned(),
        stt_engine: SttEngine::Openai,
        stt_gpu_model: DEFAULT_GPU_MODEL.to_owned(),
        tts_model: "speaches-ai/Kokoro-82M-v1.0-ONNX".to_owned(),
        tts_voice: "af_heart".to_owned(),
        tts_speed: 0.95,
        max_turn_s: 120,
    }
}

fn profile(level: CefrLevel) -> LearnerProfile {
    LearnerProfile {
        level,
        explanations: ExplanationLanguage::Native,
    }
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

/// Saves `first`, then changes one column past the repository as the recorder did, and checks
/// that SQLite kept what it kept for Python.
fn change(fixture: &Fixture, first: &SpeechSettings, case: &StoredCase) {
    block_on(fixture.speech().save(first)).expect("saves");
    let connection = fixture.inspect();
    let value = case.value.sql();
    connection
        .execute(
            &format!("UPDATE speech_settings SET {} = ?1", case.column),
            [&value],
        )
        .unwrap_or_else(|error| panic!("{}: {error}", case.describe()));
    let kept = connection
        .query_row(
            &format!("SELECT {} FROM speech_settings", case.column),
            [],
            |row| Ok(Cell::read(row.get_ref(0)?)),
        )
        .expect("the column reads");
    let (kind, recorded) = &case.stored;
    assert_eq!(
        kept,
        Cell::recorded(kind, recorded),
        "{}: what SQLite kept",
        case.describe()
    );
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

// ---------------------------------------------------------------- test_sql_storage.py

#[test]
fn nothing_saved_loads_as_none() {
    let fixture = Fixture::new();

    let (loaded, logs) = capture(|| block_on(fixture.speech().load()));

    assert_eq!(loaded.expect("loads"), None);
    assert_eq!(logs.at("WARN"), Vec::<String>::new());
}

#[tokio::test]
async fn speech_settings_round_trip() {
    let fixture = Fixture::new();
    let repository = fixture.speech();
    assert_eq!(repository.load().await.expect("loads"), None);

    repository.save(&speech_settings()).await.expect("saves");
    let changed = SpeechSettings {
        tts_voice: "am_adam".to_owned(),
        tts_speed: 1.1,
        max_turn_s: 300,
        ..speech_settings()
    };
    repository.save(&changed).await.expect("saves");

    assert_eq!(repository.load().await.expect("loads"), Some(changed));

    let gpu = SpeechSettings {
        stt_engine: SttEngine::Whispercpp,
        stt_gpu_model: "ggerganov/whisper.cpp/ggml-medium.en-q5_0.bin".to_owned(),
        ..speech_settings()
    };
    repository.save(&gpu).await.expect("saves");
    assert_eq!(repository.load().await.expect("loads"), Some(gpu));
}

#[tokio::test]
async fn every_save_updates_the_single_row() {
    let fixture = Fixture::new();
    let repository = fixture.speech();

    for max_turn_s in [120, 180, 300] {
        let settings = SpeechSettings {
            max_turn_s,
            ..speech_settings()
        };
        repository.save(&settings).await.expect("saves");
    }

    let connection = fixture.inspect();
    let rows: Vec<(i64, i64)> = connection
        .prepare("SELECT id, max_turn_s FROM speech_settings")
        .expect("speech_settings exists")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("the query runs")
        .collect::<Result<_, _>>()
        .expect("the rows read");
    assert_eq!(rows, [(1, 300)]);
}

#[tokio::test]
async fn speech_settings_saved_before_the_engine_choice_use_speaches() {
    // Python's migration 0003 gave a row saved before it Speaches and no GPU choice (`""`, which
    // the service reads as `VT_STT_GPU_MODEL`). Here the two columns' defaults do it, for a row
    // written without them.
    let fixture = Fixture::new();
    fixture
        .inspect()
        .execute(
            "INSERT INTO speech_settings (id, stt_model, tts_model, tts_voice, tts_speed, \
             max_turn_s) VALUES (1, 'Systran/faster-whisper-small.en', \
             'speaches-ai/Kokoro-82M-v1.0-ONNX', 'am_adam', 1.1, 180)",
            [],
        )
        .expect("inserted");

    let saved = fixture
        .speech()
        .load()
        .await
        .expect("loads")
        .expect("a saved row");

    assert_eq!(
        (saved.stt_engine, saved.stt_gpu_model.as_str()),
        (SttEngine::Openai, "")
    );
    assert_eq!(
        saved,
        SpeechSettings {
            stt_model: "Systran/faster-whisper-small.en".to_owned(),
            stt_gpu_model: String::new(),
            tts_voice: "am_adam".to_owned(),
            tts_speed: 1.1,
            max_turn_s: 180,
            ..speech_settings()
        }
    );
}

#[test]
fn unreadable_speech_settings_fall_back() {
    // Python's case: a turn too short for the contract. The row reads as not saved, with a
    // warning, so the environment's settings apply; the next save repairs it.
    let fixture = Fixture::new();
    let repository = fixture.speech();
    block_on(repository.save(&speech_settings())).expect("saves");
    fixture
        .inspect()
        .execute("UPDATE speech_settings SET max_turn_s = 5", [])
        .expect("changed");

    let (loaded, logs) = capture(|| block_on(repository.load()));

    assert_eq!(loaded.expect("loads"), None);
    let warnings = logs.at("WARN");
    assert_eq!(warnings.len(), 1, "{}", logs.text());
    assert!(warnings[0].contains(UNREADABLE), "{}", warnings[0]);
    let repaired = SpeechSettings {
        tts_voice: "am_adam".to_owned(),
        ..speech_settings()
    };
    block_on(repository.save(&repaired)).expect("saves");
    assert_eq!(block_on(repository.load()).expect("loads"), Some(repaired));
}

#[tokio::test]
async fn the_sql_repository_is_the_settings_port() {
    let fixture = Fixture::new();
    let port: Arc<dyn SpeechSettingsRepository> = Arc::new(fixture.speech());

    port.save(&speech_settings()).await.expect("saves");

    assert_eq!(port.load().await.expect("loads"), Some(speech_settings()));
}

// ---------------------------------------------------------------- the golden

#[tokio::test]
async fn rust_writes_the_row_python_writes() {
    let golden = golden();
    let fixture = Fixture::new();
    let repository = fixture.speech();

    for saved in &golden.saves {
        repository.save(&saved.settings()).await.expect("saves");
    }

    assert_eq!(rows_of(&fixture.inspect()), [golden_row(&golden)]);
}

#[tokio::test]
async fn a_row_python_wrote_loads_in_rust() {
    let golden = golden();
    let fixture = Fixture::new();
    let written: Vec<(String, SqlValue)> = golden_row(&golden)
        .into_iter()
        .filter_map(|(name, _kind, cell)| Some((name, cell?.sql())))
        .collect();
    let names: Vec<&str> = written.iter().map(|(name, _)| name.as_str()).collect();
    let placeholders = vec!["?"; written.len()].join(", ");
    fixture
        .inspect()
        .execute(
            &format!(
                "INSERT INTO speech_settings ({}) VALUES ({placeholders})",
                names.join(", ")
            ),
            params_from_iter(written.iter().map(|(_, value)| value)),
        )
        .expect("inserted");

    let loaded = fixture.speech().load().await.expect("loads");

    let last = golden.saves.last().expect("the golden saves settings");
    assert_eq!(loaded, Some(last.settings()));
}

#[test]
fn a_changed_row_python_refuses_loads_as_none_with_a_warning() {
    let golden = golden();
    let first = golden.saves[0].settings();
    let refused: Vec<&StoredCase> = golden
        .stored
        .iter()
        .filter(|case| case.loaded.is_none())
        .collect();
    assert!(!refused.is_empty());

    for case in refused {
        let fixture = Fixture::new();
        change(&fixture, &first, case);
        let repository = fixture.speech();

        let (loaded, logs) = capture(|| block_on(repository.load()));

        assert_eq!(loaded.expect("loads"), None, "{}", case.describe());
        let warnings = logs.at("WARN");
        assert_eq!(
            warnings.len(),
            1,
            "{}: one warning\n{}",
            case.describe(),
            logs.text()
        );
        assert!(warnings[0].contains(UNREADABLE), "{}", warnings[0]);
        // The next save repairs the row.
        block_on(repository.save(&first)).expect("saves");
        assert_eq!(
            block_on(repository.load()).expect("loads"),
            Some(first.clone()),
            "{}: repaired",
            case.describe()
        );
    }
}

#[test]
fn a_changed_row_python_reads_loads_as_python_loads_it() {
    let golden = golden();
    let first = golden.saves[0].settings();
    let read: Vec<&StoredCase> = golden
        .stored
        .iter()
        .filter(|case| case.loaded.is_some())
        .collect();
    assert!(!read.is_empty());

    for case in read {
        let fixture = Fixture::new();
        change(&fixture, &first, case);

        let (loaded, logs) = capture(|| block_on(fixture.speech().load()));

        let expected = case.loaded.as_ref().map(GoldenSettings::settings);
        assert_eq!(loaded.expect("loads"), expected, "{}", case.describe());
        assert_eq!(logs.at("WARN"), Vec::<String>::new(), "{}", case.describe());
    }
}

#[test]
fn text_that_is_not_utf8_fails_the_load_as_python_s_driver_does() {
    // `CAST(x'ff31' AS TEXT)`: text whose first byte is no UTF-8. Python's driver raised as it
    // read the row (no `None`, no warning); the next save repairs the row.
    let golden = golden();
    let first = golden.saves[0].settings();
    assert_eq!(golden.undecodable.len(), 7, "every column");

    for case in &golden.undecodable {
        let fixture = Fixture::new();
        let repository = fixture.speech();
        block_on(repository.save(&first)).expect("saves");
        let connection = fixture.inspect();
        connection
            .execute(
                &format!(
                    "UPDATE speech_settings SET {} = CAST(x'ff31' AS TEXT)",
                    case.column
                ),
                [],
            )
            .expect("changed");
        let kind: String = connection
            .query_row(
                &format!("SELECT typeof({}) FROM speech_settings", case.column),
                [],
                |row| row.get(0),
            )
            .expect("the column reads");
        assert_eq!(kind, "text", "{}", case.column);

        let (loaded, logs) = capture(|| block_on(repository.load()));

        assert!(
            matches!(loaded, Err(StorageError::Database(_))),
            "{}: Python raised {}, Rust gave {loaded:?}",
            case.column,
            case.raised
        );
        assert!(!logs.text().contains(UNREADABLE), "{}", logs.text());
        block_on(repository.save(&first)).expect("saves");
        assert_eq!(
            block_on(repository.load()).expect("loads"),
            Some(first.clone()),
            "{}: repaired",
            case.column
        );
    }
}

// ---------------------------------------------------------------- saves that overlap

/// Another connection on the file (another process) holds the write lock while a speech save
/// starts: the save waits for it instead of failing with "database is locked", and both writes
/// land. First the other connection writes the learner profile, then the speech row itself, which
/// the waiting save then replaces.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_that_another_commits_under_waits_instead_of_failing() {
    let fixture = Fixture::new();
    let speech = Arc::new(fixture.speech());
    let learner = fixture.learner();
    speech.save(&speech_settings()).await.expect("saves");
    learner.save(&profile(CefrLevel::A2)).await.expect("saves");
    let mut other = fixture.inspect();

    // The speech save, while the other connection writes the learner profile.
    let transaction = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("the write lock");
    transaction
        .execute("UPDATE learner_profile SET level = 'C1'", [])
        .expect("written");
    let new_speech = SpeechSettings {
        tts_voice: "am_adam".to_owned(),
        ..speech_settings()
    };
    let saving = tokio::spawn({
        let (speech, new_speech) = (Arc::clone(&speech), new_speech.clone());
        async move { speech.save(&new_speech).await }
    });
    pause(HOLD).await;
    transaction.commit().expect("committed");
    saving
        .await
        .expect("not cancelled")
        .expect("the save waited for the other connection");

    assert_eq!(speech.load().await.expect("loads"), Some(new_speech));
    assert_eq!(
        learner.load().await.expect("loads"),
        Some(profile(CefrLevel::C1))
    );

    // The speech save, while the other connection writes the speech row: the save lands last.
    let transaction = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("the write lock");
    transaction
        .execute("UPDATE speech_settings SET max_turn_s = 240", [])
        .expect("written");
    let gpu = SpeechSettings {
        stt_engine: SttEngine::Whispercpp,
        ..speech_settings()
    };
    let saving = tokio::spawn({
        let (speech, gpu) = (Arc::clone(&speech), gpu.clone());
        async move { speech.save(&gpu).await }
    });
    pause(HOLD).await;
    transaction.commit().expect("committed");
    saving
        .await
        .expect("not cancelled")
        .expect("the save waited for the other connection");

    assert_eq!(speech.load().await.expect("loads"), Some(gpu));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_saves_at_once_both_complete() {
    const ROUNDS: usize = 20;
    let fixture = Fixture::new();
    let speech = Arc::new(fixture.speech());
    let learner = Arc::new(fixture.learner());
    let first = speech_settings();
    let second = SpeechSettings {
        stt_engine: SttEngine::Whispercpp,
        tts_voice: "am_adam".to_owned(),
        tts_speed: 1.1,
        max_turn_s: 300,
        ..speech_settings()
    };

    for round in 0..ROUNDS {
        let level = LEVELS[round % LEVELS.len()];
        let saves = [
            // Two saves of the speech settings: either may land last.
            tokio::spawn({
                let (speech, first) = (Arc::clone(&speech), first.clone());
                async move { speech.save(&first).await }
            }),
            tokio::spawn({
                let (speech, second) = (Arc::clone(&speech), second.clone());
                async move { speech.save(&second).await }
            }),
            // A save of another table at the same time: it lands too.
            tokio::spawn({
                let learner = Arc::clone(&learner);
                async move { learner.save(&profile(level)).await }
            }),
        ];
        for save in saves {
            save.await
                .expect("not cancelled")
                .unwrap_or_else(|error| panic!("round {round}: {error}"));
        }

        let loaded = speech.load().await.expect("loads");
        assert!(
            loaded.as_ref() == Some(&first) || loaded.as_ref() == Some(&second),
            "round {round}: {loaded:?}"
        );
        assert_eq!(
            learner.load().await.expect("loads"),
            Some(profile(level)),
            "round {round}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn database_work_never_overlaps() {
    // While one operation holds the connection, no other runs, however many come at once; the
    // speech settings' loads and saves among them all succeed (Python's
    // `test_database_work_never_overlaps` runs them with the others).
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
    let speech = Arc::new(fixture.speech());
    let learner = Arc::new(fixture.learner());
    let mut work = Vec::new();
    for (level, max_turn_s) in LEVELS.into_iter().zip([120, 150, 180, 210, 240]) {
        let (speech, learner) = (Arc::clone(&speech), Arc::clone(&learner));
        work.push(tokio::spawn(async move {
            speech.load().await?;
            let settings = SpeechSettings {
                max_turn_s,
                ..speech_settings()
            };
            speech.save(&settings).await?;
            learner.load().await?;
            learner.save(&profile(level)).await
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
    let saved = speech.load().await.expect("loads").expect("saved");
    assert!(
        [120, 150, 180, 210, 240].contains(&saved.max_turn_s),
        "{}",
        saved.max_turn_s
    );
}
