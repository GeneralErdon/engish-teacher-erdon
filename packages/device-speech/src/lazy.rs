use std::sync::{Arc, Mutex, PoisonError};

use crate::EngineError;

type Load<T> = dyn Fn() -> Result<Arc<T>, EngineError> + Send + Sync;

/// An engine loaded when it is first needed and kept from then on. A failed load is tried again
/// the next time.
pub(crate) struct Lazy<T: ?Sized> {
    load: Box<Load<T>>,
    loaded: Mutex<Option<Arc<T>>>,
}

impl<T: ?Sized> Lazy<T> {
    pub(crate) fn new(
        load: impl Fn() -> Result<Arc<T>, EngineError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            load: Box::new(load),
            loaded: Mutex::new(None),
        }
    }

    /// The engine. Loading takes a while and blocks: not for an async thread.
    pub(crate) fn get(&self) -> Result<Arc<T>, EngineError> {
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(engine) = &*loaded {
            return Ok(Arc::clone(engine));
        }
        let engine = (self.load)()?;
        *loaded = Some(Arc::clone(&engine));
        Ok(engine)
    }

    /// Frees the engine once nobody uses it; the next `get` loads it again.
    pub(crate) fn unload(&self) {
        *self.loaded.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}
