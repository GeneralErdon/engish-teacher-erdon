//! A task the services start and may stop: anyone can ask whether it still runs, abort it, or
//! wait for it to end, any number of times.

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use tokio::task::AbortHandle;
use tracing::instrument::WithSubscriber;

#[derive(Clone)]
pub(crate) struct Background {
    abort: AbortHandle,
    ended: Shared<BoxFuture<'static, ()>>,
}

impl Background {
    /// Spawns `work` on the runtime, with the caller's subscriber.
    pub(crate) fn spawn(work: impl Future<Output = ()> + Send + 'static) -> Self {
        let handle = tokio::spawn(work.with_current_subscriber());
        let abort = handle.abort_handle();
        // A task that panicked or was aborted has ended too.
        let ended = handle.map(drop).boxed().shared();
        Self { abort, ended }
    }

    pub(crate) fn running(&self) -> bool {
        !self.abort.is_finished()
    }

    /// Waits for it to end. Dropping this wait leaves the task running.
    pub(crate) async fn ended(&self) {
        self.ended.clone().await;
    }

    /// Aborts it without waiting: it ends at its next await, or as the runtime drops it.
    pub(crate) fn abort(&self) {
        self.abort.abort();
    }

    pub(crate) async fn stop(&self) {
        self.abort();
        self.ended().await;
    }
}
