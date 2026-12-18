//! One download at a time through one models folder.
//!
//! A running download shows in `ModelFiles::progress()`. The first-run queue downloads several
//! models in a row, and between two of them nothing downloads while the engines restart: it
//! reserves the folder for its whole run, so Settings → Voice and Local models start nothing
//! beside it. The reservation is kept by the folder object itself, which the services share.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::ports::speech::ModelFiles;

/// The folders reserved and their owners; a folder dropped is no longer reserved.
static RESERVED: Mutex<Vec<(Weak<dyn ModelFiles>, String)>> = Mutex::new(Vec::new());

fn reserved() -> std::sync::MutexGuard<'static, Vec<(Weak<dyn ModelFiles>, String)>> {
    let mut reserved = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
    reserved.retain(|(files, _)| files.strong_count() > 0);
    reserved
}

fn same(reserved: &Weak<dyn ModelFiles>, files: &Arc<dyn ModelFiles>) -> bool {
    Weak::ptr_eq(reserved, &Arc::downgrade(files))
}

/// `owner` holds the folder: a new reservation takes it over.
pub fn reserve(files: &Arc<dyn ModelFiles>, owner: &str) {
    let mut reserved = reserved();
    reserved.retain(|(held, _)| !same(held, files));
    reserved.push((Arc::downgrade(files), owner.to_owned()));
}

/// `owner` lets the folder go; another owner's reservation stays.
pub fn release(files: &Arc<dyn ModelFiles>, owner: &str) {
    reserved().retain(|(held, holder)| !(same(held, files) && holder == owner));
}

/// The folder held for one owner until this is dropped.
#[must_use = "the folder is let go when this is dropped"]
pub struct Held {
    files: Arc<dyn ModelFiles>,
    owner: &'static str,
}

impl Drop for Held {
    fn drop(&mut self) {
        release(&self.files, self.owner);
    }
}

/// Takes the folder for `owner`, unless a download runs in it or someone holds it: one look
/// and one hold, so two services that start at once never both download.
pub fn take(files: &Arc<dyn ModelFiles>, owner: &'static str) -> Option<Held> {
    let mut reserved = reserved();
    if files.progress().is_some() || reserved.iter().any(|(held, _)| same(held, files)) {
        return None;
    }
    reserved.push((Arc::downgrade(files), owner.to_owned()));
    Some(Held {
        files: Arc::clone(files),
        owner,
    })
}

/// A download runs, or a queue holds the folder between two of its downloads.
#[must_use]
pub fn busy(files: &Arc<dyn ModelFiles>) -> bool {
    files.progress().is_some() || reserved().iter().any(|(held, _)| same(held, files))
}
