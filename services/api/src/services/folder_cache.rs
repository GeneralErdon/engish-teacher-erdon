//! One read cache for the learning folder, shared by every reader (the library's tree, panel and
//! search, the tutor's memory, the Settings status, the note-taker's listings), as
//! `folder_cache.py` keeps it.
//!
//! Texts and parsed session notes are kept by folder, path and stamp: a file is read again only
//! when its stamp changed, and a file gone from a scan is forgotten. Listing is one walk with
//! `stat` calls, so a warm look at a thousand notes touches no file's content. The stamp kept is
//! the one of the bytes read, so a version built from it always matches its text.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::domain::notebook::paths::{RelPath, SESSIONS_DIR};
use crate::domain::notebook::session::{SessionMeta, read_session_meta};
use crate::ports::notebook::{Entry, EntryKind, FolderError, FolderStore, Stamp};
use crate::pydatetime::LocalZone;

/// A folder, and a path in it.
type Key = (PathBuf, RelPath);

/// A file's text at the version read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedText {
    pub path: RelPath,
    pub text: Arc<str>,
    pub stamp: Stamp,
}

/// A note as search reads it: its title and its text folded (case and accents aside), for the
/// version `stamp` of the note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchView {
    pub stamp: Stamp,
    pub title: String,
    pub folded: Arc<str>,
}

#[derive(Default)]
struct Maps {
    texts: HashMap<Key, CachedText>,
    metas: HashMap<Key, (Stamp, Option<SessionMeta>)>,
    search: HashMap<Key, SearchView>,
}

/// `_in_scope`: whether a scan of `directory` covers `path`.
fn in_scope(path: &RelPath, directory: &RelPath, recursive: bool) -> bool {
    if recursive {
        directory.parts().is_empty() || path.is_within(directory)
    } else {
        path.parent() == *directory
    }
}

/// The cache. Its maps sit under a lock that is never held across an await.
pub struct FolderCache {
    zone: LocalZone,
    maps: Mutex<Maps>,
}

impl FolderCache {
    /// A cache reading session notes' times in `zone`.
    #[must_use]
    pub fn new(zone: LocalZone) -> Self {
        Self {
            zone,
            maps: Mutex::new(Maps::default()),
        }
    }

    /// The zone session notes' naive times are read in.
    #[must_use]
    pub fn zone(&self) -> &LocalZone {
        &self.zone
    }

    fn maps(&self) -> MutexGuard<'_, Maps> {
        self.maps.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every folder and file in the folder, from one scan (never kept: always current).
    ///
    /// # Errors
    /// The store's.
    pub async fn entries(&self, store: &dyn FolderStore) -> Result<Vec<Entry>, FolderError> {
        store.scan(&RelPath::new("."), true).await
    }

    /// The text of every file under `directory`, reading only those whose stamp changed.
    ///
    /// # Errors
    /// The store's.
    pub async fn texts(
        &self,
        store: &dyn FolderStore,
        directory: &RelPath,
        recursive: bool,
    ) -> Result<Vec<CachedText>, FolderError> {
        let root = store.root().to_path_buf();
        let files: Vec<Entry> = store
            .scan(directory, recursive)
            .await?
            .into_iter()
            .filter(|entry| entry.kind == EntryKind::File)
            .collect();
        {
            let present: HashSet<&RelPath> = files.iter().map(|entry| &entry.path).collect();
            let mut maps = self.maps();
            let gone: Vec<Key> = maps
                .texts
                .keys()
                .filter(|(folder, path)| {
                    *folder == root
                        && !present.contains(path)
                        && in_scope(path, directory, recursive)
                })
                .cloned()
                .collect();
            for key in gone {
                maps.texts.remove(&key);
                maps.search.remove(&key);
            }
        }
        let mut found = Vec::with_capacity(files.len());
        for entry in files {
            let key = (root.clone(), entry.path.clone());
            let cached = self.maps().texts.get(&key).cloned();
            let cached = match cached {
                Some(cached) if cached.stamp == entry.stamp => cached,
                _ => {
                    let Some(read) = store.read(&entry.path).await? else {
                        // Gone since the scan.
                        self.maps().texts.remove(&key);
                        continue;
                    };
                    let cached = CachedText {
                        path: entry.path,
                        text: Arc::from(read.text),
                        stamp: read.stamp,
                    };
                    self.maps().texts.insert(key, cached.clone());
                    cached
                }
            };
            found.push(cached);
        }
        Ok(found)
    }

    /// The note's search view, when it was made for this version of the note.
    #[must_use]
    pub fn search_view(&self, root: &Path, path: &RelPath, stamp: Stamp) -> Option<SearchView> {
        let key = (root.to_path_buf(), path.clone());
        self.maps()
            .search
            .get(&key)
            .filter(|view| view.stamp == stamp)
            .cloned()
    }

    /// Keeps `view` for searches of the note at `path` in the folder `root`, until it changes or
    /// leaves the folder.
    pub fn keep_search_view(&self, root: &Path, path: RelPath, view: SearchView) {
        self.maps().search.insert((root.to_path_buf(), path), view);
    }

    /// Every readable session note directly in `sessions/`, parsed once per stamp. A note whose
    /// front matter made Python raise (an impossible date, say) is left out with a warning
    /// (ruling: Python's exception stopped every reader of the folder).
    ///
    /// # Errors
    /// The store's.
    pub async fn session_metas(
        &self,
        store: &dyn FolderStore,
    ) -> Result<Vec<SessionMeta>, FolderError> {
        let root = store.root().to_path_buf();
        let sessions = RelPath::new(SESSIONS_DIR);
        let texts = self.texts(store, &sessions, false).await?;
        {
            let present: HashSet<&RelPath> = texts.iter().map(|cached| &cached.path).collect();
            let mut maps = self.maps();
            maps.metas.retain(|(folder, path), _| {
                *folder != root || present.contains(path) || path.parent() != sessions
            });
        }
        let mut metas = Vec::new();
        for cached in texts {
            let key = (root.clone(), cached.path.clone());
            let parsed = self.maps().metas.get(&key).cloned();
            let meta = match parsed {
                Some((stamp, meta)) if stamp == cached.stamp => meta,
                _ => {
                    let meta = read_session_meta(&cached.path, &cached.text, &self.zone)
                        .unwrap_or_else(|error| {
                            tracing::warn!(
                                "{} is left out of the session notes: {error}",
                                cached.path
                            );
                            None
                        });
                    self.maps().metas.insert(key, (cached.stamp, meta.clone()));
                    meta
                }
            };
            metas.extend(meta);
        }
        Ok(metas)
    }
}
