//! The note-taker reads the session notes through the read cache it is given (library Task 2;
//! spec: "API" → "The read cache": one cache, shared by every reader, "the note-taker's listings"
//! among them).
//!
//! At a start, and in every Notes pass (the mistake counts, the other pending notes to queue),
//! the worker reads every session note's front matter. Through the cache the api shares, a note
//! the Settings status or the library has just read is not read again, and the worker's own reads
//! warm the cache for them.
//!
//! The tests translate `6f457fd:services/api/tests/unit/test_notebook_worker_cache.py` and keep its
//! names (without `test_`). The worker runs over a real folder in a temporary directory, through a
//! store that records its reads (`notebook_support::RecordingStore`, Python's `CountingStore`); its
//! model is down, so a Notes pass gets as far as reading the notes, then stops. Two differences,
//! both rulings:
//! - Python's `SpyCache` recorded the folder of every `session_metas` asked of it. The Rust
//!   `FolderCache` is a concrete type with no seam, so what the spy showed is read off the
//!   store's reads instead: a note read once in all is a note read through the one cache.
//! - `WorkerDeps::cache` is required: there is no worker without a cache, so
//!   `test_without_a_cache_the_worker_keeps_one_of_its_own` becomes
//!   `a_second_recovery_reads_no_session_note_again`, through the cache given.

mod notebook_support;
#[path = "notebook_support/worker.rs"]
mod worker;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{DateTime, FixedOffset, TimeDelta, TimeZone as _};
use notebook_support::{Folder, RecordingStore};
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber as _;
use vt_api::domain::llm::environment_config;
use vt_api::domain::notebook::frontmatter::{join_front_matter, split_front_matter};
use vt_api::domain::notebook::paths::{RelPath, session_path};
use vt_api::domain::notebook::session::{SessionRecord, render_session_note};
use vt_api::ports::llm::LlmConfigRepository;
use vt_api::ports::notebook::{FolderStore, ProviderWait};
use vt_api::pyyaml::Value;
use vt_api::secret::Secret;
use vt_api::services::folder_cache::FolderCache;
use vt_api::services::learner::LearnerService;
use vt_api::services::llm::{LlmDeps, LlmService};
use vt_api::services::notebook::NoteTaker as _;
use vt_api::services::notebook_worker::{NotebookWorker, WorkerDeps};
use vt_api::services::provider_gate::ProviderGate;
use vt_contracts::learner::CefrLevel;
use vt_contracts::llm::ProviderKind;
use vt_contracts::ws::InputSource;
use worker::{
    CONVERSATION_MODEL, Events, Kind, KindModel, Models, NATIVE_LANGUAGE, NoSavedProfile, SavedLlm,
    Switch, TIMEOUT, now, profile, unavailable, zone,
};

const DOWN: &str = "The provider is down.";
/// The learner's own file in `sessions/`: no session note, read all the same.
const OWN: &str = "sessions/my-own-list.md";

fn buenos_aires() -> FixedOffset {
    FixedOffset::west_opt(3 * 3600).expect("an offset")
}

fn started() -> DateTime<FixedOffset> {
    buenos_aires()
        .with_ymd_and_hms(2026, 12, 1, 15, 30, 12)
        .single()
        .expect("a time")
}

fn earlier() -> DateTime<FixedOffset> {
    buenos_aires()
        .with_ymd_and_hms(2026, 11, 30, 10, 0, 0)
        .single()
        .expect("a time")
}

fn note() -> String {
    session_path(started(), &std::collections::HashSet::new()).to_string()
}

fn done() -> String {
    session_path(earlier(), &std::collections::HashSet::new()).to_string()
}

fn isoformat(at: DateTime<FixedOffset>) -> String {
    at.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

fn text(value: &str) -> Value {
    Value::Str(value.to_owned())
}

fn pending_note() -> String {
    let mut record = SessionRecord::new(started(), CefrLevel::B1, "Ollama · gemma".to_owned());
    record.learner("t1", "Yesterday I goed to an interview.", InputSource::Text);
    record.tutor("t1", "How did it go?", false);
    render_session_note(&record, started() + TimeDelta::minutes(20))
}

fn done_note() -> String {
    let mistake = Value::Map(Arc::new(vec![
        (text("key"), text("k")),
        (text("label"), text("Articles")),
        (
            text("examples"),
            Value::Seq(Arc::new(vec![text("I have car")])),
        ),
    ]));
    let meta = vec![
        ("type".to_owned(), text("session")),
        ("started".to_owned(), text(&isoformat(earlier()))),
        (
            "ended".to_owned(),
            text(&isoformat(earlier() + TimeDelta::minutes(20))),
        ),
        ("level".to_owned(), text("B1")),
        ("notes".to_owned(), text("done")),
        ("summary".to_owned(), text("Practicó artículos.")),
        ("mistakes".to_owned(), Value::Seq(Arc::new(vec![mistake]))),
    ];
    join_front_matter(&meta, "\n## Conversation\n\n**You:** I have car.\n\n").expect("a note")
}

/// The `root` fixture: the learning folder with the pending note, a done note and a file of the
/// learner's in `sessions/`.
fn folder() -> Folder {
    let folder = Folder::new();
    folder.put(&note(), &pending_note());
    folder.put(&done(), &done_note());
    folder.put(OWN, "Words I like.\n");
    folder
}

/// `_worker(store, cache)`: nothing saved in the LLM settings, so the Notes task follows the
/// conversation, on a local Ollama whose model is down.
fn worker_over(store: &Arc<RecordingStore>, cache: &Arc<FolderCache>) -> Arc<NotebookWorker> {
    let events = Events::default();
    let down = KindModel::new(CONVERSATION_MODEL, &events);
    down.always(Kind::Notes, unavailable(DOWN));
    let ids = AtomicUsize::new(1);
    let llm = Arc::new(LlmService::new(LlmDeps {
        repository: Arc::new(SavedLlm::new(None)) as Arc<dyn LlmConfigRepository>,
        chat_models: Arc::new(Models::of(&[&down])),
        environment: environment_config(
            ProviderKind::Ollama,
            "http://localhost:11434",
            CONVERSATION_MODEL,
            Secret::default(),
            None,
        ),
        new_id: Arc::new(move || format!("p{}", ids.fetch_add(1, Ordering::SeqCst))),
        warm_up: None,
    }));
    let root = store.root().to_path_buf();
    let store = Arc::clone(store);
    NotebookWorker::new(WorkerDeps {
        llm,
        learner: Arc::new(LearnerService::new(
            Arc::new(NoSavedProfile),
            profile(),
            NATIVE_LANGUAGE.to_owned(),
        )),
        folders: Arc::new(move |folder: &Path| -> Arc<dyn FolderStore> {
            assert_eq!(folder, root);
            Arc::clone(&store) as Arc<dyn FolderStore>
        }),
        gate: Arc::new(ProviderGate::new()) as Arc<dyn ProviderWait>,
        auto_material: Switch::new(false).reader(),
        now: Arc::new(now),
        new_id: Arc::new(|| "id-1".to_owned()),
        state_lock: Arc::new(tokio::sync::Mutex::new(())),
        cache: Arc::clone(cache),
    })
}

/// The reads of the files in `sessions/`, per path.
fn session_reads(store: &RecordingStore) -> BTreeMap<String, usize> {
    store
        .calls()
        .reads()
        .into_iter()
        .filter(|(path, _)| RelPath::new(path).parent() == RelPath::new("sessions"))
        .collect()
}

fn counted(pairs: &[(&str, usize)]) -> BTreeMap<String, usize> {
    pairs
        .iter()
        .map(|(path, count)| ((*path).to_owned(), *count))
        .collect()
}

/// `worker.run()` in a task, and the token that stops it.
fn running(worker: &Arc<NotebookWorker>) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let stop = CancellationToken::new();
    let task = tokio::spawn(
        Arc::clone(worker)
            .run(stop.clone())
            .with_current_subscriber(),
    );
    (stop, task)
}

async fn drain(worker: &NotebookWorker) {
    tokio::time::timeout(TIMEOUT, worker.drain())
        .await
        .unwrap_or_else(|_| panic!("the worker is idle within {TIMEOUT:?}"));
}

async fn stopped(stop: &CancellationToken, task: tokio::task::JoinHandle<()>) {
    stop.cancel();
    tokio::time::timeout(TIMEOUT, task)
        .await
        .unwrap_or_else(|_| panic!("run() returns within {TIMEOUT:?}"))
        .expect("run() ends without a panic");
}

fn notes_error(root: &Path) -> Value {
    let text = std::fs::read_to_string(root.join(note())).expect("the note");
    let (meta, _) = split_front_matter(&text).expect("its front matter");
    meta.into_iter()
        .find(|(key, _)| key == "notes_error")
        .map_or(Value::Null, |(_, value)| value)
}

/// The Settings status (say) has just read the session notes into the shared cache: taking up
/// what an earlier run left reads none of them again, and still finds the pending note.
#[tokio::test]
async fn recovery_reads_the_session_notes_through_the_cache_given() {
    let folder = folder();
    let root: PathBuf = folder.root.clone();
    let store = Arc::new(RecordingStore::new(&root));
    let cache = Arc::new(FolderCache::new(zone()));
    let warmed = cache
        .session_metas(&*store)
        .await
        .expect("the session notes");
    let worker = worker_over(&store, &cache);

    worker.recover(&root).await.expect("recovered");

    let mut warmed: Vec<String> = warmed.iter().map(|meta| meta.path.to_string()).collect();
    warmed.sort();
    assert_eq!(warmed, [done(), note()]);
    assert_eq!(
        session_reads(&store),
        counted(&[(&done(), 1), (&note(), 1), (OWN, 1)])
    );
    let (stop, task) = running(&worker);
    drain(&worker).await; // the pending note was queued: its pass ran, and failed
    stopped(&stop, task).await;
    let last = worker.last_error().expect("the status");
    assert!(last.contains(DOWN), "{last}");
    assert_eq!(notes_error(&root), text(DOWN));
}

/// Every look the worker takes at the session notes goes to the one cache it was given, across
/// jobs: after recovery, a Notes pass (which counts the mistakes of every session) reads the
/// other notes no more. Only the note being passed is read by itself, as before.
#[tokio::test]
async fn a_notes_pass_reads_the_session_notes_through_the_same_cache() {
    let folder = folder();
    let root = folder.root.clone();
    let store = Arc::new(RecordingStore::new(&root));
    let cache = Arc::new(FolderCache::new(zone()));
    let worker = worker_over(&store, &cache);
    let (stop, task) = running(&worker);

    worker.recover(&root).await.expect("recovered");
    drain(&worker).await;
    stopped(&stop, task).await;

    let last = worker.last_error().expect("the status");
    assert!(last.contains(DOWN), "{last}"); // not vacuous: the pass asked the model
    let reads = session_reads(&store);
    assert_eq!(reads.get(&done()), Some(&1));
    assert_eq!(reads.get(OWN), Some(&1));
}

/// Python's `test_without_a_cache_the_worker_keeps_one_of_its_own`, through the cache given
/// (there is no worker without one): a second recovery reads no session note again.
#[tokio::test]
async fn a_second_recovery_reads_no_session_note_again() {
    let folder = folder();
    let root = folder.root.clone();
    let store = Arc::new(RecordingStore::new(&root));
    let cache = Arc::new(FolderCache::new(zone()));
    let worker = worker_over(&store, &cache);

    worker.recover(&root).await.expect("recovered");
    worker.recover(&root).await.expect("recovered again");

    assert_eq!(
        session_reads(&store),
        counted(&[(&done(), 1), (&note(), 1), (OWN, 1)])
    );
}
