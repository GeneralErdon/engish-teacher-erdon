//! The note-taker, as `notebook_worker.py` runs it: after a conversation, the Notes pass
//! completes its note, updates `progress.md`, checks the exercises the learner filled in and
//! picks up what they asked for; then the Material task makes the requested material, and (with
//! Automatic material on) a little more. One job at a time, after conversations, never during a
//! turn. Before every model call it waits until no open conversation is using that task's
//! provider (re-reading Settings meanwhile, so moving the task elsewhere ends the wait). Every
//! file is re-read just before it is written, and only the agent's own parts change: the
//! learner's edits always win. Once a model has answered, its results are written even if the
//! api is stopping, so nothing is half applied.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset};
use futures::StreamExt as _;
use futures::future::BoxFuture;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::instrument::WithSubscriber as _;
use vt_contracts::llm::{LlmTask, WireProtocol};
use vt_contracts::validate::Issue;

use crate::domain::llm::ChatMessage;
use crate::domain::notebook::answers::parse_json_answer;
use crate::domain::notebook::exercises::{ExerciseVerdict, FilledItem};
use crate::domain::notebook::paths::{RelPath, STATE_FILE};
use crate::domain::notebook::state::{NotebookState, dump_state, reconcile};
use crate::ports::StorageError;
use crate::ports::notebook::{FolderError, FolderStore, FolderStoreFactory, ProviderWait};
use crate::pystr::split_whitespace;
use crate::pyyaml::Value;
use crate::services::exercise_checks::{filled, with_verdicts, write_verdicts_guarded};
use crate::services::folder_cache::FolderCache;
use crate::services::learner::LearnerService;
use crate::services::llm::{LlmService, TaskModel};
use crate::services::notebook::{JobError, NoteTaker, read_state, sentence};
use crate::teacher::notebook::{CheckAnswer, VerdictAnswer, check_messages, retry_messages};

/// Notes passes per note in one api run with the same provider and model.
pub const RUN_ATTEMPTS: usize = 3;
/// A material request that failed this often is moved to the failed list.
pub const MAX_REQUEST_ATTEMPTS: i64 = 5;
/// Automatic items tried after one conversation, made or not.
pub const AUTO_ITEMS_PER_CONVERSATION: usize = 2;
/// Characters of the conversation the Notes pass reads; longer ones keep both ends.
pub const TRANSCRIPT_BUDGET: usize = 24_000;
/// As for a request from Settings (`MaterialRequest`).
pub const REQUEST_MAX_CHARS: usize = 500;
/// At shutdown, how long the writes of an answered pass may still take.
pub const WRITES_GRACE: Duration = Duration::from_secs(5);
/// Output budgets, sent only where the protocol requires one (Anthropic's Messages API).
pub const NOTES_MAX_TOKENS: u32 = 4096;
pub const MATERIAL_MAX_TOKENS: u32 = 8192;
/// While waiting for a conversation's provider, how often Settings is read again.
pub const SETTINGS_RECHECK: Duration = Duration::from_secs(1);

/// The longest failure message kept.
const ERROR_MAX: usize = 300;
/// The shortest key redacted from a message.
const MIN_REDACTED: usize = 8;

/// A job of the note-taker.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Job {
    Notes { root: PathBuf, path: RelPath },
    Requests { root: PathBuf },
    Check { root: PathBuf, path: RelPath },
}

/// Why a step failed: nothing usable came of it (the provider failed, its answer did not parse
/// even after the retry, or the folder refused the write; the message is safe to show and
/// keyless), or the job itself cannot go on.
#[derive(Debug)]
enum Failure {
    Unusable(String),
    Job(JobError),
}

impl From<JobError> for Failure {
    fn from(error: JobError) -> Self {
        Self::Job(error)
    }
}

impl From<StorageError> for Failure {
    fn from(error: StorageError) -> Self {
        Self::Job(error.into())
    }
}

/// `" ".join(text.split())[:300]`.
fn one_line(text: &str) -> String {
    split_whitespace(text)
        .join(" ")
        .chars()
        .take(ERROR_MAX)
        .collect()
}

/// `_write_step`: a folder that refuses a step (a link out of it, a read-only folder, a missing
/// drive) fails it like any other failure, so it is counted and reported.
fn write_step<T>(outcome: Result<T, FolderError>) -> Result<T, Failure> {
    outcome.map_err(|error| match error {
        FolderError::Outside(_) | FolderError::Unavailable { .. } => {
            Failure::Unusable(one_line(&error.to_string()))
        }
        other => Failure::Job(other.into()),
    })
}

/// `_safe`: a message to store or show, without the provider's key, at most 300 characters.
fn safe(message: &str, resolved: &TaskModel) -> String {
    let key = resolved.task.config.api_key.expose();
    let message = if key.chars().count() >= MIN_REDACTED {
        message.replace(key, "[API key]")
    } else {
        message.to_owned()
    };
    let message = split_whitespace(&message).join(" ");
    if message.chars().count() <= ERROR_MAX {
        message
    } else {
        let mut cut: String = message.chars().take(ERROR_MAX - 1).collect();
        cut.push('…');
        cut
    }
}

/// `_model_verdicts`: the model's verdicts on the items it was asked about (the last one for an
/// item counts), in the order asked.
fn model_verdicts(
    to_check: &[FilledItem],
    verdicts: &[VerdictAnswer],
) -> Vec<(FilledItem, ExerciseVerdict)> {
    let by_id: HashMap<&str, &VerdictAnswer> = verdicts
        .iter()
        .map(|verdict| (verdict.item.as_str(), verdict))
        .collect();
    to_check
        .iter()
        .filter_map(|item| {
            let verdict = by_id.get(item.record.id.as_str())?;
            Some((
                item.clone(),
                ExerciseVerdict {
                    item_id: item.record.id.clone(),
                    correct: verdict.correct,
                    explanation: verdict.explanation.clone(),
                },
            ))
        })
        .collect()
}

/// Every file in the folder, as text.
async fn existing(store: &dyn FolderStore) -> Result<HashSet<String>, FolderError> {
    Ok(store
        .list(&RelPath::new("."), true)
        .await?
        .iter()
        .map(ToString::to_string)
        .collect())
}

/// What the worker is built from.
#[derive(Clone)]
pub struct WorkerDeps {
    pub llm: Arc<LlmService>,
    pub learner: Arc<LearnerService>,
    pub folders: FolderStoreFactory,
    pub gate: Arc<dyn ProviderWait>,
    pub auto_material:
        Arc<dyn Fn() -> BoxFuture<'static, Result<bool, StorageError>> + Send + Sync>,
    pub now: Arc<dyn Fn() -> DateTime<FixedOffset> + Send + Sync>,
    pub new_id: Arc<dyn Fn() -> String + Send + Sync>,
    /// Held by whoever changes `state.json` (the service and this worker).
    pub state_lock: Arc<tokio::sync::Mutex<()>>,
    pub cache: Arc<FolderCache>,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Job>,
    running: Option<Job>,
    /// Jobs queued and not yet finished (Python's `Queue.join` count).
    unfinished: usize,
}

/// The note-taker.
pub struct NotebookWorker {
    deps: WorkerDeps,
    queue: Mutex<Queue>,
    added: Notify,
    idle: Notify,
    last_error: Mutex<Option<String>>,
    state_rebuilt: AtomicBool,
    /// The last failed check per (folder, file), until that file's next check starts.
    check_errors: Mutex<HashMap<(PathBuf, RelPath), String>>,
    /// Writes that go on after the job that started them stopped.
    finishing: TaskTracker,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl NotebookWorker {
    #[must_use]
    pub fn new(deps: WorkerDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            queue: Mutex::new(Queue::default()),
            added: Notify::new(),
            idle: Notify::new(),
            last_error: Mutex::new(None),
            state_rebuilt: AtomicBool::new(false),
            check_errors: Mutex::new(HashMap::new()),
            finishing: TaskTracker::new(),
        })
    }

    /// Queues `job`, unless it is already waiting.
    fn put(&self, job: Job) {
        let mut queue = locked(&self.queue);
        if !queue.waiting.contains(&job) {
            queue.waiting.push_back(job);
            queue.unfinished += 1;
            self.added.notify_one();
        }
    }

    /// Judge the answers filled in `path` (the learner pressed "Check answers").
    pub fn enqueue_check(&self, root: &Path, path: RelPath) {
        self.put(Job::Check {
            root: root.to_path_buf(),
            path,
        });
    }

    /// Files in `root` with a check queued or running.
    #[must_use]
    pub fn checking(&self, root: &Path) -> HashSet<RelPath> {
        let queue = locked(&self.queue);
        queue
            .waiting
            .iter()
            .chain(queue.running.iter())
            .filter_map(|job| match job {
                Job::Check { root: there, path } if there == root => Some(path.clone()),
                _ => None,
            })
            .collect()
    }

    #[must_use]
    pub fn check_error(&self, root: &Path, path: &RelPath) -> Option<String> {
        locked(&self.check_errors)
            .get(&(root.to_path_buf(), path.clone()))
            .cloned()
    }

    /// Returns once every queued job, and every job they queued, is done.
    pub async fn drain(&self) {
        loop {
            let mut idle = pin!(self.idle.notified());
            idle.as_mut().enable();
            if locked(&self.queue).unfinished == 0 {
                return;
            }
            idle.await;
        }
    }

    /// The next job, once there is one; it is then the running one.
    async fn next(&self) -> Job {
        loop {
            let added = self.added.notified();
            {
                let mut queue = locked(&self.queue);
                if let Some(job) = queue.waiting.pop_front() {
                    queue.running = Some(job.clone());
                    return job;
                }
            }
            added.await;
        }
    }

    /// The running job is over, finished or stopped.
    fn done(&self) {
        let mut queue = locked(&self.queue);
        queue.running = None;
        queue.unfinished = queue.unfinished.saturating_sub(1);
        if queue.unfinished == 0 {
            self.idle.notify_waiters();
        }
    }

    fn set_last_error(&self, error: String) {
        *locked(&self.last_error) = Some(error);
    }

    async fn job(self: &Arc<Self>, job: &Job) -> Result<(), JobError> {
        match job {
            Job::Check { root, path } => self.check_job(root, path).await,
            Job::Notes { .. } => unimplemented!("the Notes pass arrives in Task 15"),
            Job::Requests { .. } => unimplemented!("material requests arrive in Task 16"),
        }
    }

    /// `_finish`: runs `step` to the end even if the job stops meanwhile (the api stopping):
    /// once a model has answered, its results are written whole. The job itself stops at once;
    /// the writes, short file operations, finish on their own.
    async fn finish<T: Send + 'static>(&self, step: impl Future<Output = T> + Send + 'static) -> T {
        let task = self.finishing.spawn(step.with_current_subscriber());
        match task.await {
            Ok(value) => value,
            Err(error) => std::panic::resume_unwind(
                error
                    .try_into_panic()
                    .unwrap_or_else(|_| Box::new("a shielded write was cancelled")),
            ),
        }
    }

    /// `_free_model`: the task's model, once no open conversation uses its provider. Settings
    /// is read again while waiting: moving the task to another provider ends the wait.
    async fn free_model(&self, task: LlmTask) -> Result<TaskModel, Failure> {
        loop {
            let resolved = self.deps.llm.task_model(task).await?;
            let wait = self.deps.gate.wait_free(&resolved.task.provider_id);
            if tokio::time::timeout(SETTINGS_RECHECK, wait).await.is_ok() {
                return Ok(resolved);
            }
        }
    }

    async fn stream(&self, task: LlmTask, messages: &[ChatMessage]) -> Result<String, Failure> {
        let resolved = self.free_model(task).await?;
        let budget = if resolved.task.config.protocol() == WireProtocol::Anthropic {
            match task {
                LlmTask::Notes => Some(NOTES_MAX_TOKENS),
                LlmTask::Material => Some(MATERIAL_MAX_TOKENS),
                LlmTask::Conversation | LlmTask::Corrections => None,
            }
        } else {
            None
        };
        let mut chunks = resolved.model.stream(messages.to_vec(), budget);
        let mut text = String::new();
        while let Some(chunk) = chunks.next().await {
            match chunk {
                Ok(chunk) => text.push_str(&chunk),
                Err(error) => return Err(Failure::Unusable(safe(&error.message, &resolved))),
            }
        }
        Ok(text)
    }

    /// `_ask`: the answer as `model` reads it; one retry that says what was wrong with the
    /// first.
    async fn ask<T>(
        &self,
        task: LlmTask,
        messages: &[ChatMessage],
        model: impl Fn(&Value) -> Result<T, Vec<Issue>> + Copy,
    ) -> Result<T, Failure> {
        let raw = self.stream(task, messages).await?;
        let error = match parse_json_answer(&raw, model) {
            Ok(answer) => return Ok(answer),
            Err(error) => error,
        };
        let retry = retry_messages(messages, &raw, &error.0);
        let raw = self.stream(task, &retry).await?;
        parse_json_answer(&raw, model).map_err(|error| Failure::Unusable(one_line(&error.0)))
    }

    /// `_change_state`: `change` applied to `state.json` as it is now, under the shared lock.
    async fn change_state(
        &self,
        store: &dyn FolderStore,
        change: impl FnOnce(NotebookState) -> NotebookState + Send,
    ) -> Result<NotebookState, FolderError> {
        let _changing = self.deps.state_lock.lock().await;
        let (state, broken) = read_state(store).await?;
        if broken {
            self.state_rebuilt.store(true, Ordering::SeqCst);
        }
        let existing = existing(store).await?;
        let state = reconcile(&state, &existing).unwrap_or(state);
        let changed = change(state);
        store
            .write(&RelPath::new(STATE_FILE), &dump_state(&changed))
            .await?;
        Ok(changed)
    }

    /// `_check_job`: judge the answers filled in one file: exact matches by the code, the rest
    /// by the Notes model. A failure (the provider, its answer, or the folder refusing the file)
    /// is kept for that file until its next check; exact matches are written whatever the model
    /// did.
    async fn check_job(self: &Arc<Self>, root: &Path, path: &RelPath) -> Result<(), JobError> {
        let key = (root.to_path_buf(), path.clone());
        locked(&self.check_errors).remove(&key);
        let store = (self.deps.folders)(root);
        let mut failure = None;
        let outcome: Result<(), Failure> = async {
            let (state, _) = write_step(read_state(&*store).await)?;
            let (to_check, matched) = write_step(filled(&*store, &state, Some(path)).await)?;
            let mut verdicts = matched;
            if !to_check.is_empty() {
                match self.judge(&to_check).await {
                    Ok(judged) => verdicts.extend(judged),
                    Err(Failure::Unusable(message)) => failure = Some(message),
                    Err(other) => return Err(other),
                }
            }
            if !verdicts.is_empty() {
                let (this, store) = (Arc::clone(self), Arc::clone(&store));
                self.finish(
                    async move { write_step(this.apply_verdicts(&*store, &verdicts).await) },
                )
                .await?;
            }
            Ok(())
        }
        .await;
        match outcome {
            Ok(()) => {}
            Err(Failure::Unusable(message)) => failure = Some(message),
            Err(Failure::Job(error)) => return Err(error),
        }
        if let Some(failure) = failure {
            tracing::warn!("Answers in {path} could not be checked: {failure}");
            let status = sentence(&format!(
                "Answers in {path} could not be checked: {failure}"
            ));
            locked(&self.check_errors).insert(key, failure);
            self.set_last_error(status);
        }
        Ok(())
    }

    /// `_judge`: the Notes model's verdicts on the items the code could not match.
    async fn judge(
        &self,
        to_check: &[FilledItem],
    ) -> Result<Vec<(FilledItem, ExerciseVerdict)>, Failure> {
        let profile = self.deps.learner.profile().await?;
        let messages = check_messages(&profile, self.deps.learner.native_language(), to_check);
        let answer = self
            .ask(LlmTask::Notes, &messages, CheckAnswer::from_value)
            .await?;
        Ok(model_verdicts(to_check, &answer.verdicts))
    }

    /// `_apply_verdicts`: the verdicts written, then recorded in `state.json` when any was.
    async fn apply_verdicts(
        &self,
        store: &dyn FolderStore,
        verdicts: &[(FilledItem, ExerciseVerdict)],
    ) -> Result<(), FolderError> {
        let judged = write_verdicts_guarded(store, verdicts).await?;
        if !judged.is_empty() {
            self.change_state(store, |state| with_verdicts(state, &judged))
                .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl NoteTaker for NotebookWorker {
    fn last_error(&self) -> Option<String> {
        locked(&self.last_error).clone()
    }

    fn state_rebuilt(&self) -> bool {
        self.state_rebuilt.load(Ordering::SeqCst)
    }

    fn enqueue_notes(&self, root: &Path, path: RelPath) {
        self.put(Job::Notes {
            root: root.to_path_buf(),
            path,
        });
    }

    fn enqueue_requests(&self, root: &Path) {
        self.put(Job::Requests {
            root: root.to_path_buf(),
        });
    }

    async fn recover(&self, _root: &Path) -> Result<(), JobError> {
        unimplemented!("the recovery arrives in Task 15")
    }

    /// One job at a time until `stop` fires; the job in progress is then dropped, and the writes
    /// of an answered step get up to [`WRITES_GRACE`] to finish.
    async fn run(self: Arc<Self>, stop: CancellationToken) {
        self.finishing.reopen();
        loop {
            let job = tokio::select! {
                biased;
                () = stop.cancelled() => break,
                job = self.next() => job,
            };
            let outcome = tokio::select! {
                biased;
                () = stop.cancelled() => None,
                outcome = self.job(&job) => Some(outcome),
            };
            if let Some(Err(error)) = &outcome {
                // One bad job must not stop the note-taker.
                tracing::error!("The note-taker could not finish a job: {error}");
                self.set_last_error(sentence(&format!(
                    "The note-taker could not finish a job: {error}"
                )));
            }
            // After the failure is on record, as Python's `task_done()` in `finally`: `drain`
            // returns only then.
            self.done();
            if outcome.is_none() {
                break;
            }
        }
        self.finishing.close();
        let _ = tokio::time::timeout(WRITES_GRACE, self.finishing.wait()).await;
    }
}
