//! The library: the `/v1/library` REST API between the UI and `api`.
//!
//! The learning folder shown inside the app: its tree, its notes (read, written only over the
//! version they were based on), moves and the trash, search, the progress panel's figures and
//! checking the exercises the learner filled in. Everything is read from the folder in use;
//! nothing is stored in the database.

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

literal_enum! {
    pub enum EntryKind { File = "file", Folder = "folder" }
}

literal_enum! {
    pub enum NoteKind {
        Session = "session",
        Exercises = "exercises",
        Guide = "guide",
        Progress = "progress",
        Note = "note",
    }
}

literal_enum! {
    pub enum Verdict { Right = "right", Wrong = "wrong" }
}

/// Characters a note written through the library may hold.
pub const FILE_TEXT_MAX: usize = 1_000_000;
pub const LIBRARY_PATH_MAX: usize = 1024;

/// Whether the learner may rename or delete an entry: `None` when allowed, else why not (the
/// note-taker finds its own material by these paths).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Protection {
    #[serde(default)]
    pub rename: Option<String>,
    #[serde(default)]
    pub delete: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeEntry {
    pub path: String,
    pub kind: EntryKind,
    #[serde(with = "crate::datetime::option")]
    pub modified: Option<DateTime<FixedOffset>>,
    pub protection: Protection,
}

/// Body of `GET /v1/library/tree`: every folder and note, as a flat list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryTree {
    pub entries: Vec<TreeEntry>,
}

/// An exercise item the note-taker wrote and keeps records of, so it can be checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExerciseItemView {
    pub id: String,
    pub set: i64,
    pub number: i64,
    pub verdict: Option<Verdict>,
}

/// A note as it is on disk now. Body of `GET`/`PUT /v1/library/file` and of the check's `202`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibraryFile {
    pub path: String,
    pub text: String,
    /// Changes whenever the file does: a write must carry the version it was based on.
    pub version: String,
    pub title: String,
    pub kind: NoteKind,
    /// The front matter, as JSON; `None` when the note has none or it cannot be read.
    pub properties: Option<serde_json::Map<String, serde_json::Value>>,
    pub properties_error: Option<String>,
    pub items: Vec<ExerciseItemView>,
    /// Recorded items the learner filled in that have no verdict yet.
    pub checkable: i64,
    /// A check of this file's answers is waiting for, or running on, the Notes model.
    pub checking: bool,
    pub check_error: Option<String>,
    /// A session note the note-taker has not completed yet.
    pub notes_pending: bool,
    pub protection: Protection,
}

/// Body of `PUT /v1/library/file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileWrite {
    pub path: String,
    pub text: String,
    /// The version the text was based on; `None` creates the file, only if it does not exist.
    pub version: Option<String>,
}

/// Body of the `409` of `PUT /v1/library/file`: the file changed since `version` (or is gone:
/// `current` is `None`). Nothing was written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibraryConflict {
    pub current: Option<LibraryFile>,
}

/// Body of `POST /v1/library/folders`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewFolder {
    pub path: String,
}

/// Body of `POST /v1/library/move`: a rename within the same folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveRequest {
    pub source: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveResult {
    pub path: String,
}

/// Where the entry went: deleting moves it to `.trash/` in the learning folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashResult {
    pub trashed_to: String,
}

/// The text around a match, in three parts, as the note wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSnippet {
    pub before: String,
    #[serde(rename = "match")]
    pub match_: String,
    pub after: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    pub path: String,
    pub title: String,
    pub name_match: bool,
    pub snippets: Vec<SearchSnippet>,
}

/// Body of `GET /v1/library/search`: name matches first, then content matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResults {
    pub results: Vec<SearchResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExerciseStats {
    pub judged: i64,
    pub right: i64,
    pub to_do: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalView {
    pub id: Option<String>,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MistakeView {
    pub key: String,
    pub label: String,
    pub sessions: i64,
    /// `exercises/<key>.md` when it exists.
    pub exercises_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentNote {
    pub path: String,
    pub kind: NoteKind,
    pub title: String,
    #[serde(with = "crate::datetime")]
    pub modified: DateTime<FixedOffset>,
}

/// Body of `GET /v1/library/dashboard`: the progress panel's figures, computed from the folder in
/// the api's local time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dashboard {
    pub streak_days: i64,
    pub practised_today: bool,
    pub week_sessions: i64,
    pub week_minutes: i64,
    pub exercises: ExerciseStats,
    pub goals: Vec<GoalView>,
    /// Why `progress.md` cannot be read, when it cannot.
    pub goals_error: Option<String>,
    pub mistakes: Vec<MistakeView>,
    pub recent: Vec<RecentNote>,
}

/// Body of `POST /v1/library/check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRequest {
    pub path: String,
}

/// Body of `GET /v1/notebook/folders`: the folders inside `path`, on the machine that runs the
/// api.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderListing {
    pub path: String,
    pub parent: Option<String>,
    pub folders: Vec<String>,
}

mod validation {
    use serde_json::Value;

    use super::{CheckRequest, FILE_TEXT_MAX, FileWrite, LIBRARY_PATH_MAX, MoveRequest, NewFolder};
    use crate::validate::{Fields, FromJson, Issue, Loc, max_length, min_length, nullable, string};

    /// A path in the folder: 1 to 1024 characters, as it is (nothing stripped).
    fn path(value: &Value, loc: Vec<Loc>) -> Result<String, Issue> {
        let text = min_length(string(value, loc.clone())?, 1, loc.clone())?;
        max_length(text, LIBRARY_PATH_MAX, loc)
    }

    /// A note's text: at most a million characters.
    fn file_text(value: &Value, loc: Vec<Loc>) -> Result<String, Issue> {
        max_length(string(value, loc.clone())?, FILE_TEXT_MAX, loc)
    }

    fn done<T>(fields: Fields<'_>, build: impl FnOnce() -> T) -> Result<T, Vec<Issue>> {
        fields.finish()?;
        Ok(build())
    }

    impl FromJson for FileWrite {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["path", "text", "version"])?;
            let path = fields.required("path", path);
            let text = fields.required("text", file_text);
            // Required, though it may be null: `None` creates the file.
            let version = fields.required("version", nullable(string));
            done(fields, || Self {
                path: path.expect("checked"),
                text: text.expect("checked"),
                version: version.expect("checked"),
            })
        }
    }

    impl FromJson for NewFolder {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["path"])?;
            let path = fields.required("path", path);
            done(fields, || Self {
                path: path.expect("checked"),
            })
        }
    }

    impl FromJson for CheckRequest {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["path"])?;
            let path = fields.required("path", path);
            done(fields, || Self {
                path: path.expect("checked"),
            })
        }
    }

    impl FromJson for MoveRequest {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["source", "target"])?;
            let source = fields.required("source", path);
            let target = fields.required("target", path);
            done(fields, || Self {
                source: source.expect("checked"),
                target: target.expect("checked"),
            })
        }
    }
}
