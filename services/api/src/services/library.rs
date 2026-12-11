//! The library, as `services/library.py` keeps it: the learning folder as the app shows it. Its
//! tree, its notes, search and the progress panel's figures (and, from Task 18, writing,
//! renaming, the trash and checks). Everything works on the folder in use (the notebook
//! service's) through the shared read cache.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, FixedOffset, NaiveDate};
use serde_json::{Map, Number, Value as Json};
use vt_contracts::library::{
    Dashboard, EntryKind, ExerciseItemView, ExerciseStats, GoalView, LibraryFile, LibraryTree,
    MistakeView, NoteKind, Protection, RecentNote, SearchResult, SearchResults, SearchSnippet,
    TreeEntry,
};

use crate::domain::library::dashboard::{exercise_stats, streak, week_figures};
use crate::domain::library::notes::{note_kind, note_title, version_of};
use crate::domain::library::paths::{LibraryPathError, NOTE_SUFFIX, library_path, protection};
use crate::domain::library::search::{fold, search};
use crate::domain::notebook::exercises::filled_items;
use crate::domain::notebook::frontmatter::{Meta, split_front_matter};
use crate::domain::notebook::mistakes::key_counts;
use crate::domain::notebook::paths::{PROGRESS_FILE, RelPath, exercises_path};
use crate::domain::notebook::progress::{GoalStatus, read_progress};
use crate::domain::notebook::session::{NoteStatus, read_session_meta};
use crate::ports::StorageError;
use crate::ports::notebook::{FileText, FolderError, FolderStore, Stamp};
use crate::pydatetime::{date_isoformat, from_timestamp_utc};
use crate::pyyaml::Value;
use crate::services::folder_cache::{FolderCache, SearchView};
use crate::services::notebook::{NoteTaker, NotebookService, read_state};
use crate::services::notebook_worker::NotebookWorker;

pub const GOALS_SHOWN: usize = 5;
pub const MISTAKES_SHOWN: usize = 5;
pub const RECENT_SHOWN: usize = 8;

/// Values a front matter property may show: YAML aliases can repeat a list without end (one that
/// holds itself, or the few hundred bytes of a "billion laughs").
pub const PROPERTY_VALUES_MAX: usize = 10_000;

/// What the library needs from the note-taking worker.
pub trait LibraryWorker: Send + Sync {
    fn enqueue_notes(&self, root: &Path, path: RelPath);
    fn enqueue_check(&self, root: &Path, path: RelPath);
    /// Files in `root` with a check queued or running.
    fn checking(&self, root: &Path) -> HashSet<RelPath>;
    fn check_error(&self, root: &Path, path: &RelPath) -> Option<String>;
}

impl LibraryWorker for NotebookWorker {
    fn enqueue_notes(&self, root: &Path, path: RelPath) {
        NoteTaker::enqueue_notes(self, root, path);
    }

    fn enqueue_check(&self, root: &Path, path: RelPath) {
        Self::enqueue_check(self, root, path);
    }

    fn checking(&self, root: &Path) -> HashSet<RelPath> {
        Self::checking(self, root)
    }

    fn check_error(&self, root: &Path, path: &RelPath) -> Option<String> {
        Self::check_error(self, root, path)
    }
}

/// Why the library refused a request. `Display` is Python's `str(error)`.
#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    /// No such note or folder (404).
    #[error("{0}")]
    NotFound(String),
    /// Something is already where an entry would go (409).
    #[error("{0}")]
    Exists(String),
    /// The note-taker keeps this entry where it is (409).
    #[error("{0}")]
    Protected(String),
    /// A path or name the library refuses (422).
    #[error(transparent)]
    Path(#[from] LibraryPathError),
    #[error(transparent)]
    Folder(#[from] FolderError),
    /// The note changed since the version a write was based on, or is gone (409, with the note
    /// as it is now).
    #[error("The note changed since it was read.")]
    Conflict(Box<Option<LibraryFile>>),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// A note's text split as the library reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    /// The front matter's properties; `None` without front matter, or when it cannot be read.
    pub properties: Option<Meta>,
    /// Why the front matter cannot be read.
    pub error: Option<String>,
    pub body: String,
}

/// `_parse`: a text with front matter gives its properties, even none (`---\n---\n` is `{}`);
/// a front matter that cannot be read gives its error, and the whole text as the body. An
/// exception Python let escape here (`FrontMatterError::escaped`) is shown the same way (ruling:
/// Python answered a 500).
#[must_use]
pub fn parse_note(text: &str) -> Parsed {
    match split_front_matter(text) {
        Ok((meta, body)) => Parsed {
            properties: (body != text).then_some(meta),
            error: None,
            body: body.to_owned(),
        },
        Err(error) => Parsed {
            properties: None,
            error: Some(error.to_string()),
            body: text.to_owned(),
        },
    }
}

/// An integer as JSON: exact within `i64` or `u64`, else the nearest `f64` (ruling), `null`
/// past `f64`'s range (ruling: Python wrote every digit, which the UI read as `Infinity`).
fn integer(digits: &str) -> Json {
    if let Ok(number) = digits.parse::<i64>() {
        return Json::from(number);
    }
    if let Ok(number) = digits.parse::<u64>() {
        return Json::from(number);
    }
    digits
        .parse::<f64>()
        .ok()
        .and_then(Number::from_f64)
        .map_or(Json::Null, Json::Number)
}

/// `_json`'s `convert`: one value, counting against `left`; a value that holds itself, and
/// anything past the budget, is `null`.
fn convert(value: &Value, left: &mut usize) -> Json {
    let Some(rest) = left.checked_sub(1) else {
        return Json::Null;
    };
    *left = rest;
    match value {
        Value::Null | Value::Recursive => Json::Null,
        Value::Bool(truth) => Json::Bool(*truth),
        Value::Int(digits) => integer(digits),
        Value::Float(float) => Number::from_f64(*float).map_or(Json::Null, Json::Number),
        Value::Str(text) => Json::String(text.clone()),
        Value::Date(date) => Json::String(date_isoformat(*date)),
        Value::DateTime(datetime) => Json::String(datetime.isoformat('T')),
        Value::Map(entries) => {
            let mut object = Map::new();
            for (key, inner) in entries.iter() {
                let inner = convert(inner, left);
                object.insert(key.py_str(), inner);
            }
            Json::Object(object)
        }
        Value::Seq(items) => Json::Array(items.iter().map(|item| convert(item, left)).collect()),
        Value::Pairs(pairs) => Json::Array(
            pairs
                .iter()
                .map(|(key, inner)| {
                    // Each pair is a tuple, one value more.
                    let Some(rest) = left.checked_sub(1) else {
                        return Json::Null;
                    };
                    *left = rest;
                    Json::Array(vec![convert(key, left), convert(inner, left)])
                })
                .collect(),
        ),
        Value::Binary(_) | Value::Set(_) => Json::String(value.py_str()),
    }
}

/// `{key: _json(value)}`: the front matter as strict JSON, each property with its own budget of
/// [`PROPERTY_VALUES_MAX`] values. Dates and times become ISO text (Python's `isoformat()`), a
/// number JSON cannot hold becomes `null`, bytes and sets their Python `str()`.
#[must_use]
pub fn properties_json(meta: &Meta) -> Map<String, Json> {
    let mut object = Map::new();
    for (key, value) in meta {
        let mut left = PROPERTY_VALUES_MAX;
        object.insert(key.clone(), convert(value, &mut left));
    }
    object
}

fn protection_of(path: &RelPath, kind: EntryKind) -> Protection {
    let (rename, delete) = protection(path, kind);
    Protection {
        rename: rename.map(str::to_owned),
        delete: delete.map(str::to_owned),
    }
}

fn is_note(path: &RelPath) -> bool {
    path.suffix() == NOTE_SUFFIX
}

/// The texts of every note in the folder, through the cache.
type Note = (RelPath, Arc<str>, Stamp);

/// `_search_notes`, on a blocking thread: each note's title and folded text from `known` when
/// its version was seen before, else made now and returned as fresh views for the cache.
fn search_notes(
    query: &str,
    notes: &[Note],
    known: &HashMap<RelPath, SearchView>,
) -> (
    Vec<crate::domain::library::search::Hit>,
    Vec<(RelPath, SearchView)>,
) {
    let mut fresh = Vec::new();
    let mut rows = Vec::with_capacity(notes.len());
    let mut folded = HashMap::with_capacity(notes.len());
    for (path, text, stamp) in notes {
        let view = if let Some(view) = known.get(path) {
            view.clone()
        } else {
            let parsed = parse_note(text);
            let view = SearchView {
                stamp: *stamp,
                title: note_title(path, parsed.properties.as_ref(), &parsed.body),
                folded: Arc::from(fold(text)),
            };
            fresh.push((path.clone(), view.clone()));
            view
        };
        rows.push((path.to_string(), view.title.clone(), text.to_string()));
        folded.insert(path.to_string(), view.folded.to_string());
    }
    (search(query, &rows, Some(&folded)), fresh)
}

/// The library.
pub struct LibraryService {
    notebook: Arc<NotebookService>,
    worker: Arc<dyn LibraryWorker>,
    cache: Arc<FolderCache>,
    now: Arc<dyn Fn() -> DateTime<FixedOffset> + Send + Sync>,
}

impl LibraryService {
    #[must_use]
    pub fn new(
        notebook: Arc<NotebookService>,
        worker: Arc<dyn LibraryWorker>,
        cache: Arc<FolderCache>,
        now: Arc<dyn Fn() -> DateTime<FixedOffset> + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            notebook,
            worker,
            cache,
            now,
        })
    }

    /// Every folder and note, from one scan.
    ///
    /// # Errors
    /// The folder's, the settings database's.
    pub async fn tree(&self) -> Result<LibraryTree, LibraryError> {
        let store = self.notebook.store().await?;
        let entries = self
            .cache
            .entries(&*store)
            .await?
            .into_iter()
            .filter(|entry| entry.kind == EntryKind::Folder || is_note(&entry.path))
            .map(|entry| TreeEntry {
                path: entry.path.to_string(),
                kind: entry.kind,
                modified: from_timestamp_utc(entry.stamp.mtime_ns),
                protection: protection_of(&entry.path, entry.kind),
            })
            .collect();
        Ok(LibraryTree { entries })
    }

    /// One note, as the app shows it.
    ///
    /// # Errors
    /// `Path` for a path the library refuses, `NotFound`, the folder's, the database's.
    pub async fn file(&self, path: &str) -> Result<LibraryFile, LibraryError> {
        let note = library_path(path, true)?;
        let store = self.notebook.store().await?;
        let Some(read) = store.read(&note).await? else {
            return Err(LibraryError::NotFound(format!("{note} does not exist.")));
        };
        Ok(self.view(&*store, &note, &read).await?)
    }

    /// `_view`: a note's view, all from the file as read.
    pub(crate) async fn view(
        &self,
        store: &dyn FolderStore,
        path: &RelPath,
        read: &FileText,
    ) -> Result<LibraryFile, FolderError> {
        let parsed = parse_note(&read.text);
        let kind = note_kind(path, parsed.properties.as_ref());
        let (state, _) = read_state(store).await?;
        let records: Vec<_> = state
            .items
            .iter()
            .filter(|item| item.path == path.as_str())
            .cloned()
            .collect();
        let waiting: Vec<_> = records
            .iter()
            .filter(|item| item.verdict.is_none())
            .cloned()
            .collect();
        let meta = if kind == NoteKind::Session {
            read_session_meta(path, &read.text, self.cache.zone())
                .ok()
                .flatten()
        } else {
            None
        };
        let root = store.root();
        Ok(LibraryFile {
            path: path.to_string(),
            text: read.text.clone(),
            version: version_of(read.stamp.mtime_ns, read.stamp.size),
            title: note_title(path, parsed.properties.as_ref(), &parsed.body),
            kind,
            properties: parsed.properties.as_ref().map(properties_json),
            properties_error: parsed.error,
            items: records
                .iter()
                .map(|item| ExerciseItemView {
                    id: item.id.clone(),
                    set: item.set,
                    number: item.number,
                    verdict: item.verdict,
                })
                .collect(),
            checkable: i64::try_from(filled_items(&read.text, &waiting).len()).unwrap_or(i64::MAX),
            checking: self.worker.checking(root).contains(path),
            check_error: self.worker.check_error(root, path),
            notes_pending: meta.is_some_and(|meta| meta.notes == NoteStatus::Pending),
            protection: protection_of(path, EntryKind::File),
        })
    }

    async fn notes(&self, store: &dyn FolderStore) -> Result<Vec<Note>, FolderError> {
        Ok(self
            .cache
            .texts(store, &RelPath::new("."), true)
            .await?
            .into_iter()
            .filter(|cached| is_note(&cached.path))
            .map(|cached| (cached.path, cached.text, cached.stamp))
            .collect())
    }

    /// Notes whose title or file name holds `query`, then those whose text does.
    ///
    /// # Errors
    /// The folder's, the settings database's.
    pub async fn search(&self, query: &str) -> Result<SearchResults, LibraryError> {
        let store = self.notebook.store().await?;
        let root = store.root().to_path_buf();
        let notes = self.notes(&*store).await?;
        let known: HashMap<RelPath, SearchView> = notes
            .iter()
            .filter_map(|(path, _, stamp)| {
                self.cache
                    .search_view(&root, path, *stamp)
                    .map(|view| (path.clone(), view))
            })
            .collect();
        let query = query.to_owned();
        let (hits, fresh) =
            tokio::task::spawn_blocking(move || search_notes(&query, &notes, &known))
                .await
                .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()));
        for (path, view) in fresh {
            self.cache.keep_search_view(&root, path, view);
        }
        Ok(SearchResults {
            results: hits
                .into_iter()
                .map(|hit| SearchResult {
                    path: hit.path,
                    title: hit.title,
                    name_match: hit.name_match,
                    snippets: hit
                        .snippets
                        .into_iter()
                        .map(|(before, match_, after)| SearchSnippet {
                            before,
                            match_,
                            after,
                        })
                        .collect(),
                })
                .collect(),
        })
    }

    /// The progress panel's figures, computed from the folder alone.
    ///
    /// # Errors
    /// The folder's, the settings database's.
    pub async fn dashboard(&self) -> Result<Dashboard, LibraryError> {
        let store = self.notebook.store().await?;
        let today = (self.now)().date_naive();
        let metas = self.cache.session_metas(&*store).await?;
        let days: HashSet<NaiveDate> = metas.iter().map(|meta| meta.started.date_naive()).collect();
        let (streak_days, practised_today) = streak(&days, today);
        let (week_sessions, week_minutes) = week_figures(&metas, today);
        let entries = self.cache.entries(&*store).await?;
        let existing: HashSet<String> = entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::File)
            .map(|entry| entry.path.to_string())
            .collect();
        let (state, _) = read_state(&*store).await?;
        let (judged, right, to_do) = exercise_stats(&state.items, &existing);
        let mut goals = Vec::new();
        let mut goals_error = None;
        if let Some(progress) = store.read(&RelPath::new(PROGRESS_FILE)).await? {
            match read_progress(Some(&progress.text)) {
                Ok(progress) => {
                    goals = progress
                        .goals
                        .into_iter()
                        .filter(|goal| goal.status == GoalStatus::Active)
                        .take(GOALS_SHOWN)
                        .map(|goal| GoalView {
                            id: goal.id,
                            title: goal.title,
                        })
                        .collect();
                }
                // An exception Python let escape is shown the same way (ruling: a 500 there).
                Err(error) => goals_error = Some(error.to_string()),
            }
        }
        let mistakes = key_counts(&metas)
            .into_iter()
            .take(MISTAKES_SHOWN)
            .map(|count| {
                let found = exercises_path(&count.key).to_string();
                MistakeView {
                    exercises_path: existing.contains(&found).then_some(found),
                    key: count.key,
                    label: count.label,
                    sessions: count.sessions,
                }
            })
            .collect();
        let progress_file = RelPath::new(PROGRESS_FILE);
        let mut notes: Vec<Note> = self
            .notes(&*store)
            .await?
            .into_iter()
            .filter(|(path, _, _)| *path != progress_file)
            .collect();
        // Newest first, stable, as Python's `sorted(..., reverse=True)`.
        notes.sort_by_key(|note| std::cmp::Reverse(note.2.mtime_ns));
        let mut recent = Vec::new();
        for (path, text, stamp) in notes {
            if recent.len() == RECENT_SHOWN {
                break;
            }
            // Dated where no calendar goes: not "recent".
            let Some(modified) = from_timestamp_utc(stamp.mtime_ns) else {
                continue;
            };
            let parsed = parse_note(&text);
            recent.push(RecentNote {
                path: path.to_string(),
                kind: note_kind(&path, parsed.properties.as_ref()),
                title: note_title(&path, parsed.properties.as_ref(), &parsed.body),
                modified,
            });
        }
        Ok(Dashboard {
            streak_days,
            practised_today,
            week_sessions,
            week_minutes,
            exercises: ExerciseStats {
                judged,
                right,
                to_do,
            },
            goals,
            goals_error,
            mistakes,
            recent,
        })
    }
}
