//! The learning folder's read cache (`vt_api::services::folder_cache`), as
//! `vt_api/services/folder_cache.py` keeps it. One cache, shared by every reader (the tree, the
//! panel, search, the tutor's memory, the Settings status, the note-taker), keeps file texts and
//! parsed session notes by folder, path and stamp:
//! - a file is read again only when its stamp (mtime and size) changed;
//! - a file gone from a scan is forgotten, but only by a scan that covers it;
//! - the cached stamp is the one of the bytes read, never the scan's;
//! - switching folders never shows the old folder's text, even at the same paths and stamps.
//!
//! The first tests translate `6f457fd:services/api/tests/unit/test_folder_cache.py` and keep its
//! names (without `test_`); its parametrized test becomes one test per case. Python's
//! `CountingStore` is `notebook_support::RecordingStore` over the real local folder on a temporary
//! directory, its `before_read` the store's hook, and `asyncio.gather` tasks spawned on a
//! multi-threaded runtime. A `CachedText` is compared as `(path, text, stamp)`.
//!
//! Then the plan's Review Focus 2 test, `a_warm_scan_of_5000_notes_reads_no_file`.
//!
//! Python's behaviours pinned here that its tests leave out, each checked by running the Python
//! cache (3.14.10) on a temporary folder:
//! - A scan forgets only the files it covers (`_in_scope`): one level of `notes/` forgets
//!   `notes/a.md`, not `notes/deeper/c.md` nor `guides/d.md`, which stay known by their stamps.
//! - A changed file that is gone before its read is forgotten: back later with the stamp it had
//!   when first read, it is read again.
//! - A search view is given only for the folder, path and stamp it was kept for; a later one
//!   replaces it; it is forgotten with its file when a scan no longer lists it.
//! - A folder error from the store (a scan or a read) is the cache's error, and the cache works
//!   on afterwards.
//!
//! And one the plan sets, not Python's tests: a folder that stops answering holds up no other
//! look through the same cache (its maps are never locked across an await).
//!
//! `folder_cache_follows_python_over_scripted_changes` replays `tests/golden/folder_cache.json`,
//! recorded by `tests/golden/record_folder_cache.py`: scripted changes to real folders, with the
//! texts, session notes, search views and reads Python's cache gave after each. It covers the
//! scope of every scan (the folder itself as `""` and `"."`, one level, nested folders, a sibling
//! whose name starts like the folder, a missing folder), files gone between the scan and the
//! read, session notes pruned only in `sessions/`, notes moving in and out of it, and two folders
//! at the same paths and stamps. Two of Python's quirks are kept there, as ruled:
//! - a session note stays parsed by its stamp after its text was forgotten: back with the same
//!   stamp and another text, its old front matter is given;
//! - a search view is forgotten only with its cached text, so a note gone between the scan and
//!   the read keeps its view, as does a view kept for a path never read.
//!
//! The ruling where Rust leaves Python: a session note whose front matter made Python raise (an
//! impossible date) stopped `session_metas`; Rust leaves the note out with one warning per
//! version (`a_session_note_python_could_not_read_is_left_out_with_a_warning`).

mod notebook_support;
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use chrono::{DateTime, FixedOffset, TimeDelta, TimeZone as _};
use notebook_support::{
    FailingStore, Folder, HungStore, RecordingStore, disk_stamp, put, rel, top, touch, unreadable,
};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use vt_api::adapters::local_folder::LocalFolderStore;
use vt_api::domain::notebook::frontmatter::join_front_matter;
use vt_api::domain::notebook::paths::RelPath;
use vt_api::domain::notebook::session::{NoteStatus, SessionMeta, read_session_meta};
use vt_api::ports::notebook::{Entry, FolderError, FolderStore, Stamp};
use vt_api::pydatetime::{LocalZone, local_zone};
use vt_api::pyyaml::Value;
use vt_api::services::folder_cache::{CachedText, FolderCache, SearchView};

const GOLDEN_TEXT: &str = include_str!("golden/folder_cache.json");

/// 2026-12-01 00:00 UTC: a modification time given to files by hand.
const MTIME_NS: i128 = 1_796_083_200_000_000_000;

/// How long a look that must not be held up may take.
const LIMIT: Duration = Duration::from_secs(10);

/// The local zone: UTC-3, as the Python tests' `TZ`. The notes here carry their own offset.
fn zone() -> LocalZone {
    local_zone(|_| FixedOffset::west_opt(3 * 3600))
}

fn new_cache() -> FolderCache {
    FolderCache::new(zone())
}

fn notes() -> RelPath {
    rel("notes")
}

/// 2026-12-01 15:30 at UTC-3.
fn started() -> DateTime<FixedOffset> {
    FixedOffset::west_opt(3 * 3600)
        .expect("an offset")
        .with_ymd_and_hms(2026, 12, 1, 15, 30, 0)
        .single()
        .expect("a time")
}

// ---------------------------------------------------------------- the cache's answers

/// The cache's error, where it must fail.
fn failure<T>(result: Result<T, FolderError>, what: &str) -> FolderError {
    match result {
        Ok(_) => panic!("{what}: answered where the folder failed"),
        Err(error) => error,
    }
}

async fn texts(
    cache: &FolderCache,
    store: &dyn FolderStore,
    directory: &RelPath,
    recursive: bool,
) -> Vec<CachedText> {
    cache
        .texts(store, directory, recursive)
        .await
        .unwrap_or_else(|error| panic!("texts of {directory} ({recursive}): {error}"))
}

async fn metas(cache: &FolderCache, store: &dyn FolderStore) -> Vec<SessionMeta> {
    cache
        .session_metas(store)
        .await
        .unwrap_or_else(|error| panic!("session_metas: {error}"))
}

async fn entries(cache: &FolderCache, store: &dyn FolderStore) -> Vec<Entry> {
    cache
        .entries(store)
        .await
        .unwrap_or_else(|error| panic!("entries: {error}"))
}

/// `LocalFolderStore(root).scan()`: the whole folder.
async fn scanned(root: &Path) -> Vec<Entry> {
    LocalFolderStore::new(root.to_path_buf())
        .scan(&top(), true)
        .await
        .unwrap_or_else(|error| panic!("scan: {error}"))
}

/// A cached text as `(path, text, stamp)`.
type Shown = (String, String, Stamp);

/// The texts as given, in their order.
fn shown(texts: &[CachedText]) -> Vec<Shown> {
    texts
        .iter()
        .map(|cached| {
            (
                cached.path.as_str().to_owned(),
                cached.text.to_string(),
                cached.stamp,
            )
        })
        .collect()
}

/// `_sorted`: the texts by path, as Python sorts paths.
fn sorted(texts: &[CachedText]) -> Vec<Shown> {
    let mut by_path: Vec<&CachedText> = texts.iter().collect();
    by_path.sort_by(|one, other| one.path.cmp(&other.path));
    by_path
        .into_iter()
        .map(|cached| {
            (
                cached.path.as_str().to_owned(),
                cached.text.to_string(),
                cached.stamp,
            )
        })
        .collect()
}

/// `_cached`: what the cache should give for `relative`: its text, and its stamp on disk now.
fn cached(root: &Path, relative: &str, text: &str) -> Shown {
    (
        relative.to_owned(),
        text.to_owned(),
        disk_stamp(&root.join(relative)),
    )
}

/// A search view as `(stamp, title, folded)`.
fn view_of(view: Option<SearchView>) -> Option<(Stamp, String, String)> {
    view.map(|view| (view.stamp, view.title, view.folded.to_string()))
}

fn view(stamp: Stamp, title: &str, folded: &str) -> SearchView {
    SearchView {
        stamp,
        title: title.to_owned(),
        folded: Arc::from(folded),
    }
}

/// Reads per path, as Python's `Counter`.
fn counted(pairs: &[(&str, usize)]) -> BTreeMap<String, usize> {
    pairs
        .iter()
        .map(|(path, count)| ((*path).to_owned(), *count))
        .collect()
}

// ---------------------------------------------------------------- session notes

/// Python's `datetime.isoformat()` of a time with whole seconds.
fn isoformat(at: DateTime<FixedOffset>) -> String {
    at.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

/// `_session`: a session note as the api writes it.
fn session(started: DateTime<FixedOffset>, notes: &str, summary: Option<&str>) -> String {
    let meta = vec![
        ("type".to_owned(), Value::Str("session".to_owned())),
        ("started".to_owned(), Value::Str(isoformat(started))),
        (
            "ended".to_owned(),
            Value::Str(isoformat(started + TimeDelta::minutes(20))),
        ),
        ("level".to_owned(), Value::Str("B1".to_owned())),
        ("notes".to_owned(), Value::Str(notes.to_owned())),
        (
            "summary".to_owned(),
            summary.map_or(Value::Null, |summary| Value::Str(summary.to_owned())),
        ),
    ];
    join_front_matter(
        &meta,
        "\n## Conversation\n\n**You:** Yesterday I goed there.\n\n",
    )
    .expect("a front matter")
}

fn pending(started: DateTime<FixedOffset>) -> String {
    session(started, "pending", None)
}

/// `_meta`: the note at `relative` on disk, as `read_session_meta` reads it.
fn meta(root: &Path, relative: &str) -> SessionMeta {
    let text = fs::read_to_string(root.join(relative)).expect("the note");
    read_session_meta(&rel(relative), &text, &zone())
        .expect("a front matter")
        .expect("a session note")
}

/// `_sorted_metas`.
fn sorted_metas(mut metas: Vec<SessionMeta>) -> Vec<SessionMeta> {
    metas.sort_by(|one, other| one.path.cmp(&other.path));
    metas
}

// ---------------------------------------------------------------- texts

/// Three notes are read once, however often they are asked for. After one changes, only it is
/// read again; a file removed is gone from the result. Files outside the folder asked for are
/// never read.
#[tokio::test]
async fn folder_cache_reads_only_changed_files() {
    let folder = Folder::new();
    let root = &folder.root;
    folder.put("notes/a.md", "# A\n");
    folder.put("notes/b.md", "# B\n");
    folder.put("notes/deeper/c.md", "# C\n");
    folder.put("guides/d.md", "# D\n");
    let store = RecordingStore::new(root);
    let cache = new_cache();
    let a = cached(root, "notes/a.md", "# A\n");
    let b = cached(root, "notes/b.md", "# B\n");
    let c = cached(root, "notes/deeper/c.md", "# C\n");

    let first = texts(&cache, &store, &notes(), true).await;
    let again = texts(&cache, &store, &notes(), true).await;

    assert_eq!(sorted(&first), [a.clone(), b.clone(), c.clone()]);
    assert_eq!(sorted(&again), [a.clone(), b, c.clone()]);
    assert_eq!(
        store.calls().reads(),
        counted(&[
            ("notes/a.md", 1),
            ("notes/b.md", 1),
            ("notes/deeper/c.md", 1)
        ])
    );

    folder.put("notes/b.md", "# B, longer now\n");
    let changed = texts(&cache, &store, &notes(), true).await;

    let new_b = cached(root, "notes/b.md", "# B, longer now\n");
    assert_eq!(sorted(&changed), [a.clone(), new_b.clone(), c]);
    assert_eq!(
        store.calls().reads(),
        counted(&[
            ("notes/a.md", 1),
            ("notes/b.md", 2),
            ("notes/deeper/c.md", 1)
        ])
    );

    fs::remove_file(folder.path("notes/deeper/c.md")).expect("removed");
    let removed = texts(&cache, &store, &notes(), true).await;

    assert_eq!(sorted(&removed), [a, new_b]);
    assert_eq!(
        store.calls().reads(),
        counted(&[
            ("notes/a.md", 1),
            ("notes/b.md", 2),
            ("notes/deeper/c.md", 1)
        ])
    );
}

/// Every reader asks for its own part of the folder (search for all of it, the panel for
/// `sessions/`): a file read for one is not read again for another while its stamp holds. One
/// level of a folder does not count the files deeper down as gone, since they are still there.
#[tokio::test]
async fn folder_cache_scopes_share_their_reads() {
    let folder = Folder::new();
    let root = &folder.root;
    folder.put("notes/a.md", "# A\n");
    folder.put("notes/deeper/c.md", "# C\n");
    folder.put("guides/d.md", "# D\n");
    let store = RecordingStore::new(root);
    let cache = new_cache();
    let a = cached(root, "notes/a.md", "# A\n");
    let c = cached(root, "notes/deeper/c.md", "# C\n");
    let d = cached(root, "guides/d.md", "# D\n");

    let everything = texts(&cache, &store, &top(), true).await;
    let in_notes = texts(&cache, &store, &notes(), true).await;
    let one_level = texts(&cache, &store, &notes(), false).await;
    let notes_again = texts(&cache, &store, &notes(), true).await;

    assert_eq!(sorted(&everything), [d, a.clone(), c.clone()]);
    assert_eq!(sorted(&in_notes), [a.clone(), c.clone()]);
    assert_eq!(sorted(&notes_again), [a.clone(), c]);
    assert_eq!(sorted(&one_level), [a]);
    assert_eq!(
        store.calls().reads(),
        counted(&[
            ("guides/d.md", 1),
            ("notes/a.md", 1),
            ("notes/deeper/c.md", 1)
        ])
    );
}

/// A file gone from a scan is dropped, not merely hidden: when a file with the very same stamp
/// appears there later (a sync tool restoring it with its old modification time, but with
/// another text), that text is read.
#[tokio::test]
async fn folder_cache_forgets_a_file_gone_from_a_scan() {
    let folder = Folder::new();
    let file = folder.put("notes/a.md", "# Mine\n");
    let stamp = disk_stamp(&file);
    let store = RecordingStore::new(&folder.root);
    let cache = new_cache();

    assert_eq!(
        shown(&texts(&cache, &store, &notes(), true).await),
        [("notes/a.md".to_owned(), "# Mine\n".to_owned(), stamp)]
    );

    fs::remove_file(&file).expect("removed");

    assert_eq!(
        shown(&texts(&cache, &store, &notes(), true).await),
        Vec::<Shown>::new()
    );

    folder.put("notes/a.md", "# Them\n"); // the same size
    touch(&file, stamp.mtime_ns);
    assert_eq!(disk_stamp(&file), stamp);

    assert_eq!(
        shown(&texts(&cache, &store, &notes(), true).await),
        [("notes/a.md".to_owned(), "# Them\n".to_owned(), stamp)]
    );
    assert_eq!(store.calls().reads()["notes/a.md"], 2);
}

/// Anti-goal: "A stale editor overwrites a newer file". Obsidian saves the note between the
/// cache's scan and its read: the cached stamp is the stamp of the bytes read (the new ones),
/// never the scan's, so the version the library hands out always belongs to its text.
#[tokio::test]
async fn folder_cache_keeps_the_stamp_of_the_text_it_read() {
    let folder = Folder::new();
    let file = folder.put("notes/a.md", "# Draft\n");
    let store = RecordingStore::new(&folder.root);
    let reads = AtomicUsize::new(0);
    let saved = file.clone();
    store.set_before(move |call| {
        if call.is_read_of("notes/a.md") && reads.fetch_add(1, Ordering::SeqCst) == 0 {
            fs::write(&saved, "# Draft, saved in Obsidian\n").expect("Obsidian saves");
        }
    });

    let found = texts(&new_cache(), &store, &notes(), true).await;

    assert_eq!(
        shown(&found),
        [cached(
            &folder.root,
            "notes/a.md",
            "# Draft, saved in Obsidian\n"
        )]
    );
}

/// Review Focus 5: another app replaces the file with a new one of the same size ("teh" →
/// "the") and another modification time. The new text is read, with its stamp.
async fn same_size_new_mtime_is_read_again(shift_ns: i128) {
    let folder = Folder::new();
    let file = folder.put("notes/interview.md", "- teh interview\n");
    let before = disk_stamp(&file);
    let store = RecordingStore::new(&folder.root);
    let cache = new_cache();
    let path = "notes/interview.md".to_owned();

    assert_eq!(
        shown(&texts(&cache, &store, &notes(), true).await),
        [(path.clone(), "- teh interview\n".to_owned(), before)]
    );

    let replacement = folder.beside("interview.md.new");
    fs::write(&replacement, "- the interview\n").expect("written");
    touch(&replacement, before.mtime_ns + shift_ns);
    fs::rename(&replacement, &file).expect("replaced");
    let after = disk_stamp(&file);
    assert_eq!(after.size, before.size);
    assert_ne!(after.mtime_ns, before.mtime_ns);

    assert_eq!(
        shown(&texts(&cache, &store, &notes(), true).await),
        [(path, "- the interview\n".to_owned(), after)]
    );
    assert_eq!(store.calls().reads()["notes/interview.md"], 2);
}

#[tokio::test]
async fn folder_cache_same_size_new_mtime_is_read_again_with_a_later_mtime() {
    same_size_new_mtime_is_read_again(1_000_000_000).await;
}

#[tokio::test]
async fn folder_cache_same_size_new_mtime_is_read_again_with_an_earlier_mtime_restored_from_a_backup()
 {
    same_size_new_mtime_is_read_again(-3_600_000_000_000).await;
}

// ---------------------------------------------------------------- entries

/// The tree and the panel's "recent" need only stamps: one scan of the whole folder each time,
/// no file read, and never stale.
#[tokio::test]
async fn folder_cache_entries_are_one_scan_of_the_whole_folder() {
    let folder = Folder::new();
    folder.put("progress.md", "# Goals\n");
    folder.put("sessions/2026-12-01-1530.md", &pending(started()));
    folder.put("guides/job/interviews.md", "# Interviews\n");
    let store = RecordingStore::new(&folder.root);
    let cache = new_cache();

    let found = entries(&cache, &store).await;

    assert_eq!(found, scanned(&folder.root).await);
    assert_eq!(store.calls().scans(), [(".".to_owned(), true)]);
    assert_eq!(store.calls().reads(), BTreeMap::new());

    folder.put("notes/new.md", "# New\n");
    let later = entries(&cache, &store).await;

    assert_eq!(later, scanned(&folder.root).await);
    assert!(later.iter().any(|entry| entry.path == rel("notes/new.md")));
    assert_eq!(store.calls().scans().len(), 2);
    assert_eq!(store.calls().reads(), BTreeMap::new());
}

// ---------------------------------------------------------------- session notes

/// The tutor's memory, the Settings status and the note-taker read every session note's front
/// matter: each file in `sessions/` is read once per stamp, the learner's own files there too
/// (they are no session note, and stay none until they change). As before the cache, only the
/// files directly in `sessions/` count, and nothing outside it is read.
#[tokio::test]
async fn folder_cache_parses_session_notes_once_per_stamp() {
    let folder = Folder::new();
    let root = &folder.root;
    let waiting = "sessions/2026-12-01-1530.md";
    let done = "sessions/2026-11-30-1000.md";
    let own = "sessions/my-own-list.md";
    folder.put(waiting, &pending(started()));
    folder.put(
        done,
        &session(started() - TimeDelta::days(1), "done", Some("Done.")),
    );
    folder.put(own, "Words I like: thrilled, eager.\n");
    folder.put(
        "sessions/old/2025-01-01-0800.md",
        &pending(started() - TimeDelta::days(365)),
    );
    folder.put("guides/job/interviews.md", "# Interviews\n");
    let store = RecordingStore::new(root);
    let cache = new_cache();

    let first = metas(&cache, &store).await;
    let again = metas(&cache, &store).await;

    assert_eq!(sorted_metas(first), [meta(root, done), meta(root, waiting)]);
    assert_eq!(sorted_metas(again), [meta(root, done), meta(root, waiting)]);
    assert_eq!(
        store.calls().reads(),
        counted(&[(waiting, 1), (done, 1), (own, 1)])
    );

    // The note-taker completes the pending note: only it is read again.
    folder.put(
        waiting,
        &session(started(), "done", Some("Practised an interview.")),
    );
    let completed = metas(&cache, &store).await;

    assert_eq!(
        sorted_metas(completed),
        [meta(root, done), meta(root, waiting)]
    );
    assert_eq!(meta(root, waiting).notes, NoteStatus::Done);
    assert_eq!(
        store.calls().reads(),
        counted(&[(waiting, 2), (done, 1), (own, 1)])
    );

    // The learner deletes the older note: it is gone, and nothing is read.
    fs::remove_file(folder.path(done)).expect("removed");
    let remaining = metas(&cache, &store).await;

    assert_eq!(remaining, [meta(root, waiting)]);
    assert_eq!(
        store.calls().reads(),
        counted(&[(waiting, 2), (done, 1), (own, 1)])
    );
}

// ---------------------------------------------------------------- one cache, many folders

/// Review Focus 5: the folder is switched in Settings while the cache is warm. Both folders hold
/// the same relative paths, with the same sizes and modification times, so only the folder tells
/// them apart: each store gets its own texts, session notes and entries, before and after
/// switching back.
#[tokio::test]
async fn folder_cache_never_mixes_folders() {
    let folder = Folder::new();
    let (one, two) = (folder.beside("one"), folder.beside("two"));
    for (root, word) in [(&one, "uno"), (&two, "dos")] {
        put(root, "notes/a.md", &format!("# Folder {word}\n"));
        put(
            root,
            "sessions/2026-12-01-1530.md",
            &session(started(), "pending", Some(&format!("Summary {word}."))),
        );
        touch(&root.join("notes/a.md"), MTIME_NS);
        touch(&root.join("sessions/2026-12-01-1530.md"), MTIME_NS);
    }
    put(&two, "notes/only-in-two.md", "# Only in two\n");
    for relative in ["notes/a.md", "sessions/2026-12-01-1530.md"] {
        assert_eq!(
            disk_stamp(&one.join(relative)),
            disk_stamp(&two.join(relative))
        );
    }
    let first = RecordingStore::new(&one);
    let second = RecordingStore::new(&two);
    let cache = new_cache();

    let one_texts = texts(&cache, &first, &notes(), true).await;
    let one_metas = metas(&cache, &first).await;
    let two_texts = texts(&cache, &second, &notes(), true).await;
    let two_metas = metas(&cache, &second).await;
    let two_entries = entries(&cache, &second).await;
    let one_again = texts(&cache, &first, &notes(), true).await;
    let one_metas_again = metas(&cache, &first).await;
    let one_entries = entries(&cache, &first).await;

    let summaries = |metas: &[SessionMeta]| -> Vec<Option<String>> {
        metas.iter().map(|meta| meta.summary.clone()).collect()
    };
    assert_eq!(
        sorted(&one_texts),
        [cached(&one, "notes/a.md", "# Folder uno\n")]
    );
    assert_eq!(
        sorted(&one_again),
        [cached(&one, "notes/a.md", "# Folder uno\n")]
    );
    assert_eq!(
        sorted(&two_texts),
        [
            cached(&two, "notes/a.md", "# Folder dos\n"),
            cached(&two, "notes/only-in-two.md", "# Only in two\n"),
        ]
    );
    assert_eq!(summaries(&one_metas), [Some("Summary uno.".to_owned())]);
    assert_eq!(
        summaries(&one_metas_again),
        [Some("Summary uno.".to_owned())]
    );
    assert_eq!(summaries(&two_metas), [Some("Summary dos.".to_owned())]);
    assert_eq!(one_entries, scanned(&one).await);
    assert_eq!(two_entries, scanned(&two).await);
    assert_eq!(second.calls().reads()["notes/a.md"], 1);
    assert_eq!(second.calls().reads()["sessions/2026-12-01-1530.md"], 1);
}

/// The api makes a new store each time it looks at the folder in use (`folders=
/// LocalFolderStore`): the cache is keyed by the folder, not by the store object, or it would
/// never be warm.
#[tokio::test]
async fn folder_cache_is_shared_by_stores_on_the_same_folder() {
    let folder = Folder::new();
    let root = &folder.root;
    folder.put("notes/a.md", "# A\n");
    folder.put("sessions/2026-12-01-1530.md", &pending(started()));
    let cache = new_cache();
    let first = RecordingStore::new(root);
    let later = RecordingStore::new(root);

    texts(&cache, &first, &notes(), true).await;
    metas(&cache, &first).await;
    let found = texts(&cache, &later, &notes(), true).await;
    let found_metas = metas(&cache, &later).await;

    assert_eq!(shown(&found), [cached(root, "notes/a.md", "# A\n")]);
    assert_eq!(found_metas, [meta(root, "sessions/2026-12-01-1530.md")]);
    assert_eq!(later.calls().reads(), BTreeMap::new());
}

// ---------------------------------------------------------------- audit (library Task 2)

/// The panel, search and the Settings status ask at the same moment, on a cold cache: each gets
/// every note with its own text and stamp, nothing fails, and afterwards the cache is warm for
/// all of them (one more look reads nothing).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn folder_cache_concurrent_readers_agree() {
    let folder = Folder::new();
    let root = &folder.root;
    folder.put("notes/a.md", "# A\n");
    folder.put("notes/deeper/c.md", "# C\n");
    folder.put("sessions/2026-12-01-1530.md", &pending(started()));
    let store = Arc::new(RecordingStore::new(root));
    let cache = Arc::new(new_cache());
    let a = cached(root, "notes/a.md", "# A\n");
    let c = cached(root, "notes/deeper/c.md", "# C\n");
    let note = cached(root, "sessions/2026-12-01-1530.md", &pending(started()));

    let look = |directory: RelPath, recursive: bool| {
        let (cache, store) = (Arc::clone(&cache), Arc::clone(&store));
        tokio::spawn(async move { texts(&cache, &*store, &directory, recursive).await })
    };
    let panel = look(notes(), true);
    let search = look(top(), true);
    let one_level = look(notes(), false);
    let status = {
        let (cache, store) = (Arc::clone(&cache), Arc::clone(&store));
        tokio::spawn(async move { metas(&cache, &*store).await })
    };
    let panel_again = look(notes(), true);

    let panel = panel.await.expect("the panel's look");
    let search = search.await.expect("search's look");
    let one_level = one_level.await.expect("the one-level look");
    let status = status.await.expect("the status' look");
    let panel_again = panel_again.await.expect("the panel's second look");

    assert_eq!(sorted(&panel), [a.clone(), c.clone()]);
    assert_eq!(sorted(&panel_again), [a.clone(), c.clone()]);
    assert_eq!(sorted(&search), [a.clone(), c.clone(), note.clone()]);
    assert_eq!(sorted(&one_level), std::slice::from_ref(&a));
    assert_eq!(status, [meta(root, "sessions/2026-12-01-1530.md")]);
    let reads = store.calls().reads();

    assert_eq!(
        sorted(&texts(&cache, &*store, &top(), true).await),
        [a, c, note]
    );
    assert_eq!(
        metas(&cache, &*store).await,
        [meta(root, "sessions/2026-12-01-1530.md")]
    );
    assert_eq!(store.calls().reads(), reads);
}

/// The learner deletes a note (or a whole folder) in Obsidian between the cache's scan and its
/// read: that note is left out, nothing fails, and it is not read again later.
#[tokio::test]
async fn folder_cache_leaves_out_a_file_gone_before_its_read() {
    let folder = Folder::new();
    let root = &folder.root;
    folder.put("notes/a.md", "# A\n");
    folder.put("notes/b.md", "# B\n");
    folder.put("notes/deeper/c.md", "# C\n");
    let store = RecordingStore::new(root);
    let (b, deeper) = (folder.path("notes/b.md"), folder.path("notes/deeper"));
    store.set_before(move |call| {
        if call.is_read_of("notes/b.md") {
            fs::remove_file(&b).expect("Obsidian deletes the note");
        }
        if call.is_read_of("notes/deeper/c.md") {
            fs::remove_dir_all(&deeper).expect("Obsidian deletes the folder");
        }
    });
    let cache = new_cache();

    let found = texts(&cache, &store, &notes(), true).await;
    store.clear_before();
    let again = texts(&cache, &store, &notes(), true).await;

    assert_eq!(shown(&found), [cached(root, "notes/a.md", "# A\n")]);
    assert_eq!(shown(&again), [cached(root, "notes/a.md", "# A\n")]);
    assert_eq!(
        store.calls().reads(),
        counted(&[
            ("notes/a.md", 1),
            ("notes/b.md", 1),
            ("notes/deeper/c.md", 1)
        ])
    );
}

/// The cache reads what `scan` lists, `.json` files included (callers keep what they show), and
/// nothing else: never the note-taker's `.tutor/state.json`, another app's dot-folder, a file
/// that is no note, or a folder whose name ends in `.md`.
#[tokio::test]
async fn folder_cache_gives_what_the_scan_lists() {
    let folder = Folder::new();
    let root = &folder.root;
    folder.put("notes/a.md", "# A\n");
    folder.put("notes/cards.json", "{\"cards\": []}\n");
    folder.put("notes/picture.png", "not a note\n");
    folder.put("notes/.draft.md", "# Hidden\n");
    folder.put("notes/archive.md/old.md", "# Old\n");
    folder.put(".tutor/state.json", "{}\n");
    folder.put(".obsidian/app.json", "{}\n");
    let store = RecordingStore::new(root);

    let found = texts(&new_cache(), &store, &top(), true).await;

    assert_eq!(
        sorted(&found),
        [
            cached(root, "notes/a.md", "# A\n"),
            cached(root, "notes/archive.md/old.md", "# Old\n"),
            cached(root, "notes/cards.json", "{\"cards\": []}\n"),
        ]
    );
    assert_eq!(
        store.calls().reads().into_keys().collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "notes/a.md".to_owned(),
            "notes/archive.md/old.md".to_owned(),
            "notes/cards.json".to_owned(),
        ])
    );
}

/// A session note renamed within `sessions/` is known by its new name; moved out of `sessions/`
/// it is no session note any more (its text is the moved file's, under its new path); moved
/// back, it counts again. A rename keeps the stamp, so only the path tells the places apart.
#[tokio::test]
async fn folder_cache_follows_a_session_note_that_moves() {
    let folder = Folder::new();
    let root = &folder.root;
    let waiting = "sessions/2026-12-01-1530.md";
    let renamed = "sessions/interview.md";
    let moved = "notes/interview.md";
    folder.put(waiting, &pending(started()));
    let store = RecordingStore::new(root);
    let cache = new_cache();
    assert_eq!(metas(&cache, &store).await, [meta(root, waiting)]);

    store
        .move_entry(&rel(waiting), &rel(renamed))
        .await
        .expect("renamed");
    let after_rename = metas(&cache, &store).await;

    assert_eq!(
        after_rename
            .iter()
            .map(|meta| meta.path.clone())
            .collect::<Vec<_>>(),
        [rel(renamed)]
    );
    assert_eq!(after_rename, [meta(root, renamed)]);

    store
        .move_entry(&rel(renamed), &rel(moved))
        .await
        .expect("moved");

    assert_eq!(metas(&cache, &store).await, Vec::<SessionMeta>::new());
    assert_eq!(
        shown(&texts(&cache, &store, &notes(), true).await),
        [cached(root, moved, &pending(started()))]
    );

    store
        .move_entry(&rel(moved), &rel(waiting))
        .await
        .expect("moved back");

    assert_eq!(metas(&cache, &store).await, [meta(root, waiting)]);
    assert_eq!(
        shown(&texts(&cache, &store, &notes(), true).await),
        Vec::<Shown>::new()
    );
}

// ---------------------------------------------------------------- Review Focus 2

/// Review Focus 2: a vault of 5,000 notes, 200 of them session notes. The first look reads each
/// file once, and the session notes are not read again for the tutor's memory; a warm look at
/// the whole folder, at `notes/`, at the session notes and at the tree reads no file at all.
/// One note changed is the only file the next look reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_warm_scan_of_5000_notes_reads_no_file() {
    const SESSIONS: usize = 200;
    const NOTES: usize = 5000 - SESSIONS;
    let folder = Folder::new();
    for number in 0..NOTES {
        folder.put(
            &format!("notes/topic-{:02}/note-{number:04}.md", number / 100),
            &format!(
                "# Note {number}\n\nSome text about topic {}.\n",
                number / 100
            ),
        );
    }
    for number in 0..SESSIONS {
        let at = started() - TimeDelta::hours(i64::try_from(number).expect("a small number"));
        folder.put(
            &format!("sessions/session-{number:03}.md"),
            &session(at, "done", Some(&format!("Session {number}."))),
        );
    }
    let store = RecordingStore::new(&folder.root);
    let cache = new_cache();

    let cold = texts(&cache, &store, &top(), true).await;
    let cold_metas = metas(&cache, &store).await;
    let cold_entries = entries(&cache, &store).await;

    assert_eq!(cold.len(), NOTES + SESSIONS);
    assert_eq!(cold_metas.len(), SESSIONS);
    let reads = store.calls().reads();
    assert_eq!(reads.len(), NOTES + SESSIONS, "every file read");
    assert!(reads.values().all(|count| *count == 1), "a file read twice");

    store.calls().clear();
    let warm = texts(&cache, &store, &top(), true).await;
    let warm_notes = texts(&cache, &store, &notes(), true).await;
    let warm_metas = metas(&cache, &store).await;
    let warm_entries = entries(&cache, &store).await;

    assert_eq!(
        store.calls().read_paths(),
        Vec::<String>::new(),
        "a warm look read files"
    );
    assert_eq!(sorted(&warm), sorted(&cold));
    assert_eq!(warm_notes.len(), NOTES);
    assert_eq!(sorted_metas(warm_metas), sorted_metas(cold_metas));
    assert_eq!(warm_entries, cold_entries);

    folder.put("notes/topic-07/note-0700.md", "# Note 700, rewritten\n");
    store.calls().clear();
    let after_edit = texts(&cache, &store, &top(), true).await;

    assert_eq!(store.calls().read_paths(), ["notes/topic-07/note-0700.md"]);
    assert_eq!(after_edit.len(), NOTES + SESSIONS);
}

// ---------------------------------------------------------------- pinned from Python

/// Python's `_in_scope`: a scan forgets only the files it covers. Every file is deleted, then one
/// level of `notes/` is scanned: it forgets `notes/a.md`, not `notes/deeper/c.md` nor
/// `guides/d.md`. When the three come back with their old stamps (and other texts of the same
/// size), only `notes/a.md` is read again; the other two are still known by their stamps.
#[tokio::test]
async fn a_scan_forgets_only_the_files_it_covers() {
    let folder = Folder::new();
    let root = &folder.root;
    let files = [
        ("notes/a.md", "# A\n", "# X\n"),
        ("notes/deeper/c.md", "# C\n", "# Y\n"),
        ("guides/d.md", "# D\n", "# Z\n"),
    ];
    let stamps: Vec<Stamp> = files
        .iter()
        .map(|(relative, text, _)| disk_stamp(&folder.put(relative, text)))
        .collect();
    let store = RecordingStore::new(root);
    let cache = new_cache();
    texts(&cache, &store, &top(), true).await;
    for (relative, _, _) in files {
        fs::remove_file(folder.path(relative)).expect("removed");
    }

    assert_eq!(
        shown(&texts(&cache, &store, &notes(), false).await),
        Vec::<Shown>::new()
    );

    for ((relative, _, restored), stamp) in files.iter().zip(&stamps) {
        let file = folder.put(relative, restored);
        touch(&file, stamp.mtime_ns);
        assert_eq!(disk_stamp(&file), *stamp);
    }
    let again = texts(&cache, &store, &top(), true).await;

    assert_eq!(
        sorted(&again),
        [
            ("guides/d.md".to_owned(), "# D\n".to_owned(), stamps[2]),
            ("notes/a.md".to_owned(), "# X\n".to_owned(), stamps[0]),
            (
                "notes/deeper/c.md".to_owned(),
                "# C\n".to_owned(),
                stamps[1]
            ),
        ]
    );
    assert_eq!(
        store.calls().reads(),
        counted(&[
            ("guides/d.md", 1),
            ("notes/a.md", 2),
            ("notes/deeper/c.md", 1)
        ])
    );
}

/// A note the cache knows changes, then is deleted between the scan and the read: it is left
/// out and forgotten, so when it comes back with the stamp it had first (and another text), it
/// is read again.
#[tokio::test]
async fn a_changed_file_gone_before_its_read_is_forgotten() {
    let folder = Folder::new();
    let file = folder.put("notes/b.md", "# B\n");
    let first = disk_stamp(&file);
    let store = RecordingStore::new(&folder.root);
    let cache = new_cache();
    texts(&cache, &store, &notes(), true).await;

    folder.put("notes/b.md", "# B changed\n");
    let deleted = file.clone();
    store.set_before(move |call| {
        if call.is_read_of("notes/b.md") {
            fs::remove_file(&deleted).expect("deleted");
        }
    });

    assert_eq!(
        shown(&texts(&cache, &store, &notes(), true).await),
        Vec::<Shown>::new()
    );

    store.clear_before();
    folder.put("notes/b.md", "# Q\n");
    touch(&file, first.mtime_ns);
    assert_eq!(disk_stamp(&file), first);

    assert_eq!(
        shown(&texts(&cache, &store, &notes(), true).await),
        [("notes/b.md".to_owned(), "# Q\n".to_owned(), first)]
    );
    assert_eq!(store.calls().reads(), counted(&[("notes/b.md", 3)]));
}

/// A search view is given back only for the folder, the path and the stamp it was kept for; a
/// view kept later for the same note replaces it; once the note changes, the new version has
/// none until one is kept for it.
#[tokio::test]
async fn search_views_are_kept_by_folder_path_and_stamp() {
    let folder = Folder::new();
    let root = &folder.root;
    let other = folder.beside("other");
    fs::create_dir(&other).expect("another folder");
    let file = folder.put("notes/a.md", "# A\n");
    let stamp = disk_stamp(&file);
    let path = rel("notes/a.md");
    let store = RecordingStore::new(root);
    let cache = new_cache();

    assert_eq!(view_of(cache.search_view(root, &path, stamp)), None);

    let found = texts(&cache, &store, &notes(), true).await;
    assert_eq!(shown(&found), [cached(root, "notes/a.md", "# A\n")]);
    cache.keep_search_view(root, path.clone(), view(stamp, "A", "# a\n"));

    let kept = Some((stamp, "A".to_owned(), "# a\n".to_owned()));
    assert_eq!(view_of(cache.search_view(root, &path, stamp)), kept);
    let later = Stamp {
        mtime_ns: stamp.mtime_ns + 1,
        size: stamp.size,
    };
    assert_eq!(view_of(cache.search_view(root, &path, later)), None);
    assert_eq!(view_of(cache.search_view(&other, &path, stamp)), None);
    assert_eq!(
        view_of(cache.search_view(root, &rel("notes/b.md"), stamp)),
        None
    );

    cache.keep_search_view(root, path.clone(), view(stamp, "A2", "# a2\n"));
    assert_eq!(
        view_of(cache.search_view(root, &path, stamp)),
        Some((stamp, "A2".to_owned(), "# a2\n".to_owned()))
    );

    folder.put("notes/a.md", "# A longer\n");
    let changed = disk_stamp(&file);
    texts(&cache, &store, &notes(), true).await;
    assert_eq!(view_of(cache.search_view(root, &path, changed)), None);
}

/// A note's search view is forgotten with the note, when a scan no longer lists it: back with
/// the same stamp, it has no view until one is kept again.
#[tokio::test]
async fn a_search_view_is_forgotten_with_its_file() {
    let folder = Folder::new();
    let root = &folder.root;
    let file = folder.put("notes/a.md", "# A\n");
    let stamp = disk_stamp(&file);
    let path = rel("notes/a.md");
    let store = RecordingStore::new(root);
    let cache = new_cache();
    texts(&cache, &store, &notes(), true).await;
    cache.keep_search_view(root, path.clone(), view(stamp, "A", "# a\n"));

    fs::remove_file(&file).expect("removed");
    texts(&cache, &store, &notes(), false).await;

    assert_eq!(view_of(cache.search_view(root, &path, stamp)), None);

    folder.put("notes/a.md", "# B\n");
    touch(&file, stamp.mtime_ns);
    assert_eq!(disk_stamp(&file), stamp);
    texts(&cache, &store, &notes(), true).await;

    assert_eq!(view_of(cache.search_view(root, &path, stamp)), None);
}

/// A folder that cannot be read: each look fails with the store's own error, and nothing but a
/// scan is asked of it. The same cache then works on the folder once it can be read.
#[tokio::test]
async fn a_folder_that_cannot_be_read_fails_every_look() {
    let folder = Folder::new();
    folder.put("notes/a.md", "# A\n");
    folder.put("sessions/2026-12-01-1530.md", &pending(started()));
    let failing = FailingStore::new(&folder.root, unreadable());
    let cache = new_cache();

    assert_eq!(
        failure(cache.entries(&failing).await, "entries"),
        unreadable()
    );
    assert_eq!(
        failure(cache.texts(&failing, &notes(), true).await, "texts"),
        unreadable()
    );
    assert_eq!(
        failure(cache.session_metas(&failing).await, "session_metas"),
        unreadable()
    );
    assert!(
        failing
            .calls()
            .all()
            .iter()
            .all(|call| matches!(call, notebook_support::Call::Scan(..))),
        "{:?}",
        failing.calls().all()
    );

    let store = RecordingStore::new(&folder.root);
    assert_eq!(
        shown(&texts(&cache, &store, &notes(), true).await),
        [cached(&folder.root, "notes/a.md", "# A\n")]
    );
    assert_eq!(
        metas(&cache, &store).await,
        [meta(&folder.root, "sessions/2026-12-01-1530.md")]
    );
}

/// A read that fails (one note the learner may not read) fails the look with the store's error;
/// the cache works on afterwards, each note with its own text.
#[tokio::test]
async fn a_read_that_fails_fails_the_look_and_the_cache_works_on() {
    let folder = Folder::new();
    let root = &folder.root;
    folder.put("notes/a.md", "# A\n");
    folder.put("notes/b.md", "# B\n");
    let failing = FailingStore::when(root, |call| call.is_read_of("notes/b.md").then(unreadable));
    let cache = new_cache();

    assert_eq!(
        failure(cache.texts(&failing, &notes(), true).await, "texts"),
        unreadable()
    );

    let store = RecordingStore::new(root);
    assert_eq!(
        sorted(&texts(&cache, &store, &notes(), true).await),
        [
            cached(root, "notes/a.md", "# A\n"),
            cached(root, "notes/b.md", "# B\n"),
        ]
    );
}

/// The plan's rule: the cache's maps are never locked across an await. A read that hangs (a note
/// on a network share that stopped answering) holds up no other look through the same cache:
/// another folder, another part of the same folder, and the tree all answer meanwhile. Released,
/// the hung look ends with its text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hung_folder_holds_up_no_other_look() {
    let folder = Folder::new();
    let root = folder.root.clone();
    folder.put("notes/a.md", "# A\n");
    folder.put("guides/d.md", "# D\n");
    let elsewhere = folder.beside("elsewhere");
    put(&elsewhere, "notes/b.md", "# B\n");
    put(
        &elsewhere,
        "sessions/2026-12-01-1530.md",
        &pending(started()),
    );
    let hung = Arc::new(HungStore::when(&root, |call| call.is_read_of("notes/a.md")));
    let cache = Arc::new(new_cache());

    let stuck = {
        let (cache, hung) = (Arc::clone(&cache), Arc::clone(&hung));
        tokio::spawn(async move { texts(&cache, &*hung, &notes(), true).await })
    };
    tokio::time::timeout(LIMIT, hung.holding(1))
        .await
        .expect("the read of notes/a.md reached the hold");

    let other = RecordingStore::new(&elsewhere);
    let other_texts = tokio::time::timeout(LIMIT, texts(&cache, &other, &top(), true))
        .await
        .expect("another folder's texts held up");
    let other_metas = tokio::time::timeout(LIMIT, metas(&cache, &other))
        .await
        .expect("another folder's session notes held up");
    let guides = tokio::time::timeout(LIMIT, texts(&cache, &*hung, &rel("guides"), true))
        .await
        .expect("another part of the folder held up");
    let tree = tokio::time::timeout(LIMIT, entries(&cache, &*hung))
        .await
        .expect("the tree held up");

    assert_eq!(
        sorted(&other_texts),
        [
            cached(&elsewhere, "notes/b.md", "# B\n"),
            cached(
                &elsewhere,
                "sessions/2026-12-01-1530.md",
                &pending(started())
            ),
        ]
    );
    assert_eq!(
        other_metas,
        [meta(&elsewhere, "sessions/2026-12-01-1530.md")]
    );
    assert_eq!(shown(&guides), [cached(&root, "guides/d.md", "# D\n")]);
    assert_eq!(tree, scanned(&root).await);
    assert!(!stuck.is_finished(), "the hung read was not held");

    hung.release();
    let released = tokio::time::timeout(LIMIT, stuck)
        .await
        .expect("the released look ends")
        .expect("the look's task");
    assert_eq!(shown(&released), [cached(&root, "notes/a.md", "# A\n")]);
}

// ---------------------------------------------------------------- against Python, step by step

#[derive(Deserialize)]
struct Golden {
    versions: Versions,
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Versions {
    python: String,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    steps: Vec<Json>,
}

fn text_field<'a>(step: &'a Json, key: &str) -> &'a str {
    step[key]
        .as_str()
        .unwrap_or_else(|| panic!("{key} in {step}"))
}

fn stamp_of(step: &Json) -> Stamp {
    Stamp {
        mtime_ns: i128::from(step["mtime_ns"].as_i64().expect("mtime_ns")),
        size: step["size"].as_u64().expect("size"),
    }
}

const fn notes_word(status: NoteStatus) -> &'static str {
    match status {
        NoteStatus::Pending => "pending",
        NoteStatus::Done => "done",
    }
}

/// Runs one step of a scenario on the folders under `base`; what it gave (`result` and `reads`),
/// when it gives anything.
async fn replay(cache: &FolderCache, base: &Path, step: &Json) -> Option<(Json, Json)> {
    let root = base.join(step["folder"].as_str().unwrap_or("one"));
    fs::create_dir_all(&root).expect("the folder");
    if let Some(path) = step["put"].as_str() {
        let file = put(&root, path, text_field(step, "text"));
        touch(
            &file,
            i128::from(step["mtime_ns"].as_i64().expect("mtime_ns")),
        );
        return None;
    }
    if let Some(path) = step["remove"].as_str() {
        fs::remove_file(root.join(path)).expect("removed");
        return None;
    }
    if let Some(paths) = step["move"].as_array() {
        let (source, target) = (
            paths[0].as_str().expect("a source"),
            paths[1].as_str().expect("a target"),
        );
        let target = root.join(target);
        fs::create_dir_all(target.parent().expect("a parent")).expect("the target's folder");
        fs::rename(root.join(source), target).expect("moved");
        return None;
    }
    if let Some(directory) = step["texts"].as_str() {
        let store = RecordingStore::new(&root);
        let vanish: Vec<String> = step["vanish"]
            .as_array()
            .map(|paths| {
                paths
                    .iter()
                    .map(|path| path.as_str().expect("a path").to_owned())
                    .collect()
            })
            .unwrap_or_default();
        let folder = root.clone();
        store.set_before(move |call| {
            if let Some(path) = vanish.iter().find(|path| call.is_read_of(path)) {
                let _ = fs::remove_file(folder.join(path));
            }
        });
        let recursive = step["recursive"].as_bool().expect("recursive");
        let found = cache
            .texts(&store, &rel(directory), recursive)
            .await
            .unwrap_or_else(|error| panic!("texts: {error}"));
        let result = found
            .iter()
            .map(|cached| {
                json!([
                    cached.path.as_str(),
                    &*cached.text,
                    i64::try_from(cached.stamp.mtime_ns).expect("a 64-bit time"),
                    cached.stamp.size,
                ])
            })
            .collect();
        return Some((Json::Array(result), json!(store.calls().read_paths())));
    }
    if step.get("metas").is_some() {
        let store = RecordingStore::new(&root);
        let found = cache
            .session_metas(&store)
            .await
            .unwrap_or_else(|error| panic!("session_metas: {error}"));
        let result = found
            .iter()
            .map(|meta| json!([meta.path.as_str(), notes_word(meta.notes), meta.summary]))
            .collect();
        return Some((Json::Array(result), json!(store.calls().read_paths())));
    }
    if let Some(path) = step["keep_view"].as_str() {
        cache.keep_search_view(
            &root,
            rel(path),
            view(stamp_of(step), text_field(step, "title"), ""),
        );
        return None;
    }
    if let Some(path) = step["view"].as_str() {
        let found = cache.search_view(&root, &rel(path), stamp_of(step));
        return Some((json!(found.map(|view| view.title)), Json::Null));
    }
    panic!("an unknown step: {step}")
}

/// Every scenario of the golden, step by step: each look gives Python's texts (with their
/// stamps), session notes and search views, and reads the files Python's read, in its order.
#[tokio::test]
async fn folder_cache_follows_python_over_scripted_changes() {
    let golden: Golden = serde_json::from_str(GOLDEN_TEXT).expect("the golden");
    assert_eq!(golden.versions.python, "3.14.10");
    let mut failures = Vec::new();
    for scenario in &golden.scenarios {
        let base = tempfile::TempDir::new().expect("a temporary folder");
        let cache = new_cache();
        for (number, step) in scenario.steps.iter().enumerate() {
            let Some((result, reads)) = replay(&cache, base.path(), step).await else {
                continue;
            };
            if result != step["result"] {
                failures.push(format!(
                    "{} (step {number}, {step}): gave {result}",
                    scenario.name
                ));
            }
            if !reads.is_null() && reads != step["reads"] {
                failures.push(format!(
                    "{} (step {number}): read {reads}, Python read {}",
                    scenario.name, step["reads"]
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} differences from Python:\n{}",
        failures.len(),
        failures
            .iter()
            .take(20)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

// ---------------------------------------------------------------- the ruling

/// A session note `started` on an impossible day.
const IMPOSSIBLE_DAY: &str =
    "---\ntype: session\nstarted: 2026-02-30 10:00:00\nnotes: pending\n---\n";

/// Ruling: Python's `read_session_meta` raised `ValueError` ("day 30 must be in range 1..28 for
/// month 2 in year 2026") out of `session_metas`, which stopped every reader of the folder. Rust
/// leaves that note out, gives the others, and warns once per version of the note: "{path} is
/// left out of the session notes: {error}". The note is parsed once per stamp, like the others.
#[tokio::test]
async fn a_session_note_python_could_not_read_is_left_out_with_a_warning() {
    let folder = Folder::new();
    let root = &folder.root;
    let bad = "sessions/2026-02-30-1000.md";
    folder.put("sessions/2026-12-01-1530.md", &pending(started()));
    folder.put(bad, IMPOSSIBLE_DAY);
    folder.put(
        "sessions/2026-12-02-1530.md",
        &pending(started() + TimeDelta::days(1)),
    );
    let error = read_session_meta(&rel(bad), IMPOSSIBLE_DAY, &zone())
        .expect_err("Python raised on this note");
    assert!(error.escaped, "{error}");
    let warning = support::Line {
        level: "WARN".to_owned(),
        target: "vt_api::services::folder_cache".to_owned(),
        text: format!("{bad} is left out of the session notes: {error}"),
    };
    let store = RecordingStore::new(root);
    let cache = new_cache();
    let others = [
        meta(root, "sessions/2026-12-01-1530.md"),
        meta(root, "sessions/2026-12-02-1530.md"),
    ];

    let (first, logs) = support::capture(cache.session_metas(&store)).await;

    assert_eq!(first.expect("the other notes"), others);
    assert_eq!(logs.warnings(), std::slice::from_ref(&warning));

    store.calls().clear();
    let (again, logs) = support::capture(cache.session_metas(&store)).await;

    assert_eq!(again.expect("the other notes"), others);
    assert_eq!(store.calls().read_paths(), Vec::<String>::new());
    assert_eq!(logs.warnings(), Vec::<support::Line>::new());

    folder.put(bad, &format!("{IMPOSSIBLE_DAY}\nEdited.\n"));
    let edited = read_session_meta(&rel(bad), &format!("{IMPOSSIBLE_DAY}\nEdited.\n"), &zone())
        .expect_err("still raised");
    let (after_edit, logs) = support::capture(cache.session_metas(&store)).await;

    assert_eq!(after_edit.expect("the other notes"), others);
    assert_eq!(store.calls().read_paths(), [bad]);
    assert_eq!(
        logs.warnings(),
        [support::Line {
            text: format!("{bad} is left out of the session notes: {edited}"),
            ..warning
        }]
    );
}
