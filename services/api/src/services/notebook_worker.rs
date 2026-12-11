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

use chrono::NaiveDate;

use crate::domain::llm::ChatMessage;
use crate::domain::notebook::answers::parse_json_answer;
use crate::domain::notebook::exercises::{
    ExerciseSet, ExerciseVerdict, FilledItem, append_set, set_numbers,
};
use crate::domain::notebook::frontmatter::{FrontMatterError, Meta, set_keys};
use crate::domain::notebook::guides::render_guide;
use crate::domain::notebook::mistakes::{KeyCount, key_counts, normalise_key, recurring};
use crate::domain::notebook::paths::{
    PROGRESS_FILE, RelPath, SESSIONS_DIR, STATE_FILE, exercises_path, guide_path, slugify,
};
use crate::domain::notebook::progress::{
    AgentWrote, GOAL_TITLE_MAX, ProgressData, apply_progress, read_progress,
};
use crate::domain::notebook::session::{NoteStatus, read_session_meta, transcript_for_model};
use crate::domain::notebook::state::{
    CreatedFile, ExerciseItemRecord, FailedRequest, MaterialKind, NotebookState, QueuedRequest,
    RequestSource, dump_state, reconcile, was_deleted,
};
use crate::ports::StorageError;
use crate::ports::notebook::{
    Expected, FolderError, FolderStore, FolderStoreFactory, ProviderWait,
};
use crate::pystr::{casefold, split_whitespace, strip};
use crate::pyyaml::Value;
use crate::services::exercise_checks::{filled, with_verdicts, write_verdicts_guarded};
use crate::services::folder_cache::FolderCache;
use crate::services::learner::LearnerService;
use crate::services::llm::{LlmService, TaskModel};
use crate::services::notebook::{JobError, NoteTaker, read_state, sentence};
use crate::teacher::notebook::{
    CheckAnswer, MaterialPlan, NotesAnswer, NotesContext, VerdictAnswer, check_messages,
    exercises_messages, guide_messages, notes_messages, plan_messages, retry_messages,
};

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
/// The examples kept per mistake.
const EXAMPLES_MAX: usize = 5;

/// A guarded write: done; left alone on purpose (the file is gone, done or broken); or the file
/// kept changing under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Written,
    Skipped,
    Conflict,
}

/// One piece of material written: what `state.json` must remember about it.
#[derive(Debug, Clone, Default)]
struct Made {
    created: Option<CreatedFile>,
    items: Vec<ExerciseItemRecord>,
}

/// An automatic item to try.
enum Maker {
    Exercises { count: KeyCount, exists: bool },
    Guide { title: String },
}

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

impl From<FolderError> for Failure {
    fn from(error: FolderError) -> Self {
        Self::Job(error.into())
    }
}

impl From<FrontMatterError> for Failure {
    fn from(error: FrontMatterError) -> Self {
        Self::Job(error.into())
    }
}

/// `_progress_left_alone`.
fn progress_left_alone(reason: &str) -> String {
    format!(
        "progress.md could not be read ({}); the agent left it alone.",
        reason.trim_end_matches(['.', ' '])
    )
}

/// `_requests_of`: what the learner asked for, trimmed and bounded like a request from Settings.
fn requests_of(answer: &NotesAnswer) -> Vec<String> {
    answer
        .requests
        .iter()
        .map(|request| {
            let cut: String = split_whitespace(request)
                .join(" ")
                .chars()
                .take(REQUEST_MAX_CHARS)
                .collect();
            strip(&cut).to_owned()
        })
        .filter(|text| !text.is_empty())
        .collect()
}

fn text_value(value: &str) -> Value {
    Value::Str(value.to_owned())
}

fn text(value: &str) -> Value {
    Value::Str(value.to_owned())
}

fn texts(values: &[String]) -> Value {
    Value::Seq(Arc::new(values.iter().map(|value| text(value)).collect()))
}

fn mapping(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(Arc::new(
        entries
            .into_iter()
            .map(|(key, value)| (text(key), value))
            .collect(),
    ))
}

/// `_mistakes`: one entry per key; the same mistake listed twice (or spelled two ways) is one.
fn mistakes(answer: &NotesAnswer, known: &[String]) -> Value {
    let mut order: Vec<String> = Vec::new();
    let mut labels: HashMap<String, String> = HashMap::new();
    let mut examples: HashMap<String, Vec<String>> = HashMap::new();
    for mistake in &answer.mistakes {
        let key = normalise_key(&mistake.key, known);
        if !labels.contains_key(&key) {
            order.push(key.clone());
            labels.insert(key.clone(), mistake.label.clone());
        }
        let kept = examples.entry(key).or_default();
        for example in &mistake.examples {
            if !kept.contains(example) {
                kept.push(example.clone());
            }
        }
    }
    Value::Seq(Arc::new(
        order
            .into_iter()
            .map(|key| {
                let shown: Vec<String> = examples
                    .get(&key)
                    .map(|found| found.iter().take(EXAMPLES_MAX).cloned().collect())
                    .unwrap_or_default();
                let label = labels.get(&key).cloned().unwrap_or_default();
                mapping(vec![
                    ("key", text(&key)),
                    ("label", text(&label)),
                    ("examples", texts(&shown)),
                ])
            })
            .collect(),
    ))
}

/// `_request_failed`: the request one attempt older, failed past `MAX_REQUEST_ATTEMPTS`.
fn request_failed(fresh: NotebookState, id: &str, message: &str) -> NotebookState {
    let mut state = fresh;
    let mut requests = Vec::with_capacity(state.requests.len());
    for mut queued in std::mem::take(&mut state.requests) {
        if queued.id != id {
            requests.push(queued);
            continue;
        }
        // Saturating: past `MAX_REQUEST_ATTEMPTS` the request is failed and its count dropped.
        let attempts = queued.attempts.saturating_add(1);
        if attempts >= MAX_REQUEST_ATTEMPTS {
            state.failed.push(FailedRequest {
                id: queued.id,
                text: queued.text,
                error: message.to_owned(),
            });
        } else {
            queued.attempts = attempts;
            queued.error = Some(message.to_owned());
            requests.push(queued);
        }
    }
    state.requests = requests;
    state
}

/// `_record`: what was made, remembered.
fn record(mut state: NotebookState, made: Made) -> NotebookState {
    state.created.extend(made.created);
    state.items.extend(made.items);
    state
}

/// `_exercise_candidates`: recurring keys that need a set: no file yet (and not deleted), or
/// every recorded item in theirs answered.
fn exercise_candidates(
    state: &NotebookState,
    counts: &[KeyCount],
    existing: &HashSet<String>,
) -> Vec<KeyCount> {
    recurring(counts)
        .into_iter()
        .filter(|count| {
            let path = exercises_path(&count.key).to_string();
            if was_deleted(
                state,
                MaterialKind::Exercises,
                &slugify(&count.key, "untitled"),
            ) {
                return false;
            }
            let mut records = state
                .items
                .iter()
                .filter(|item| item.path == path)
                .peekable();
            !existing.contains(&path)
                || (records.peek().is_some() && records.all(|item| item.verdict.is_some()))
        })
        .collect()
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

/// `_free_write`: `text` at `base`, or `-2`, `-3`… when that name is taken; never overwrite.
async fn free_write(
    store: &dyn FolderStore,
    base: &RelPath,
    text: &str,
) -> Result<RelPath, Failure> {
    for number in 1..100 {
        let path = if number == 1 {
            base.clone()
        } else {
            let name = format!("{}-{number}{}", base.stem(), base.suffix());
            base.with_name(&name).unwrap_or_else(|_| base.clone())
        };
        if write_step(
            store
                .write_if_unchanged(&path, text, Expected::Absent)
                .await,
        )? {
            return Ok(path);
        }
    }
    Err(Failure::Unusable(format!("No free name for {base}")))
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
    /// Notes passes in this run per (folder, note, provider id, model).
    attempts: Mutex<HashMap<(PathBuf, RelPath, String, String), usize>>,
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
            attempts: Mutex::new(HashMap::new()),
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
            Job::Notes { root, path } => self.notes_job(root, path).await,
            Job::Requests { root } => {
                let store = (self.deps.folders)(root);
                self.requests(&store).await
            }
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

    fn today(&self) -> NaiveDate {
        (self.deps.now)().date_naive()
    }

    /// `_guarded`: read, change, write only if nobody wrote in between (once more if someone
    /// did); `apply` answering `None` means "leave the file alone".
    async fn guarded(
        &self,
        store: &dyn FolderStore,
        path: &RelPath,
        mut apply: impl FnMut(Option<&str>) -> Option<String> + Send,
    ) -> Result<Outcome, FolderError> {
        for _ in 0..2 {
            let read = store.read(path).await?;
            let Some(text) = apply(read.as_ref().map(|read| read.text.as_str())) else {
                return Ok(Outcome::Skipped);
            };
            let expected = read.map_or(Expected::Absent, |read| Expected::Stamp(read.stamp));
            if store.write_if_unchanged(path, &text, expected).await? {
                return Ok(Outcome::Written);
            }
        }
        tracing::warn!("{path} kept changing while the note-taker wrote it; left alone");
        Ok(Outcome::Conflict)
    }

    /// `change_state` run to its end even if the job stops meanwhile.
    async fn finish_change(
        self: &Arc<Self>,
        store: &Arc<dyn FolderStore>,
        change: impl FnOnce(NotebookState) -> NotebookState + Send + 'static,
    ) -> Result<NotebookState, FolderError> {
        let (this, store) = (Arc::clone(self), Arc::clone(store));
        self.finish(async move { this.change_state(&*store, change).await })
            .await
    }

    /// `_current_state`: `state.json`, rebuilt (and reported) when broken, or missing while
    /// other notes show the agent has worked here before.
    async fn current_state(
        &self,
        store: &dyn FolderStore,
        note: &RelPath,
    ) -> Result<NotebookState, FolderError> {
        let read = store.read(&RelPath::new(STATE_FILE)).await?;
        let (state, broken) = read_state(store).await?;
        let others = if broken || read.is_some() {
            false
        } else {
            store
                .list(&RelPath::new(SESSIONS_DIR), false)
                .await?
                .iter()
                .any(|path| path != note)
        };
        if broken || others {
            self.state_rebuilt.store(true, Ordering::SeqCst);
        }
        let existing = existing(store).await?;
        Ok(reconcile(&state, &existing).unwrap_or(state))
    }

    /// `_progress`: `progress.md` and, when it cannot be read, why (the agent then leaves it
    /// alone). An error Python let escape reads as broken too (ruling).
    async fn progress(
        &self,
        store: &dyn FolderStore,
    ) -> Result<(Option<ProgressData>, Option<String>), FolderError> {
        let Some(read) = store.read(&RelPath::new(PROGRESS_FILE)).await? else {
            return Ok((None, None));
        };
        Ok(match read_progress(Some(&read.text)) {
            Ok(progress) => (Some(progress), None),
            Err(error) => (None, Some(error.to_string())),
        })
    }

    /// `_notes_job`: one Notes pass over a pending note, within its run's attempts, then what
    /// follows a pass: the other pending notes, the requests, automatic material.
    async fn notes_job(self: &Arc<Self>, root: &Path, path: &RelPath) -> Result<(), JobError> {
        let store = (self.deps.folders)(root);
        let Some(read) = store.read(path).await? else {
            return Ok(());
        };
        let meta = read_session_meta(path, &read.text, self.deps.cache.zone())?;
        if meta.is_none_or(|meta| meta.notes == NoteStatus::Done) {
            return Ok(());
        }
        let resolved = self.deps.llm.task_model(LlmTask::Notes).await?;
        let budget = (
            root.to_path_buf(),
            path.clone(),
            resolved.task.provider_id.clone(),
            resolved.task.config.model.clone(),
        );
        if locked(&self.attempts).get(&budget).copied().unwrap_or(0) >= RUN_ATTEMPTS {
            return Ok(());
        }
        let added = match self.notes_pass(&store, path, &read.text).await {
            Ok(added) => added,
            Err(Failure::Job(error)) => return Err(error),
            Err(Failure::Unusable(message)) => {
                *locked(&self.attempts).entry(budget).or_insert(0) += 1;
                tracing::warn!(
                    "Notes for {path} in {} could not be taken: {message}",
                    root.display()
                );
                let (this, store, failed) = (Arc::clone(self), Arc::clone(&store), path.clone());
                let reason = message.clone();
                self.finish(async move { this.note_failed(&*store, &failed, &reason).await })
                    .await?;
                self.set_last_error(sentence(&format!(
                    "Notes for {path} could not be taken: {message}"
                )));
                return Ok(());
            }
        };
        self.queue_pending(root, path).await?;
        self.requests(&store).await?;
        self.automatic(&store, &added).await
    }

    /// `_queue_pending`: the folder's other pending notes.
    async fn queue_pending(&self, root: &Path, skip: &RelPath) -> Result<(), FolderError> {
        let store = (self.deps.folders)(root);
        for meta in self.deps.cache.session_metas(&*store).await? {
            if meta.notes == NoteStatus::Pending && meta.path != *skip {
                NoteTaker::enqueue_notes(self, root, meta.path);
            }
        }
        Ok(())
    }

    /// `_note_failed`: the note's attempts and why, unless it is gone, broken or done. When the
    /// front matter cannot be written, the note is left as it is, with a warning.
    async fn note_failed(
        &self,
        store: &dyn FolderStore,
        path: &RelPath,
        message: &str,
    ) -> Result<(), FolderError> {
        let zone = self.deps.cache.zone();
        let failed = |text: Option<&str>| -> Option<String> {
            let text = text?;
            let meta = read_session_meta(path, text, zone).ok().flatten()?;
            if meta.notes == NoteStatus::Done {
                return None;
            }
            let updates = vec![
                (
                    "notes_attempts".to_owned(),
                    Value::Int((i128::from(meta.attempts) + 1).to_string()),
                ),
                ("notes_error".to_owned(), text_value(message)),
            ];
            match set_keys(text, &updates) {
                Ok(written) => Some(written),
                Err(error) => {
                    tracing::warn!("{path} keeps no record of its failed notes: {error}");
                    None
                }
            }
        };
        self.guarded(store, path, failed).await?;
        Ok(())
    }

    /// `_notes_pass`: ask, then apply; the titles of the goals this pass added.
    async fn notes_pass(
        self: &Arc<Self>,
        store: &Arc<dyn FolderStore>,
        path: &RelPath,
        text: &str,
    ) -> Result<Vec<String>, Failure> {
        let state = self.current_state(&**store, path).await?;
        let counts = key_counts(&self.deps.cache.session_metas(&**store).await?);
        let (progress, _) = self.progress(&**store).await?;
        let (to_check, matched) = filled(&**store, &state, None).await?;
        let transcript = transcript_for_model(text, TRANSCRIPT_BUDGET)?;
        let profile = self.deps.learner.profile().await?;
        let messages = notes_messages(NotesContext {
            transcript: &transcript,
            profile: &profile,
            native_language: self.deps.learner.native_language(),
            known_keys: &counts,
            progress: progress.as_ref(),
            to_check: &to_check,
            today: self.today(),
        })
        .map_err(|error| Failure::Unusable(error.to_string()))?;
        let answer = self
            .ask(LlmTask::Notes, &messages, NotesAnswer::from_value)
            .await?;
        // The provider answers again; what goes wrong below says so.
        *locked(&self.last_error) = None;
        let (this, store, path) = (Arc::clone(self), Arc::clone(store), path.clone());
        self.finish(async move {
            this.apply_notes(&store, &path, answer, &counts, matched, &to_check)
                .await
        })
        .await
    }

    /// `_apply_notes`: the note completed, then `progress.md`, the verdicts, and `state.json`
    /// with the verdicts, the requests and what the agent now owns.
    async fn apply_notes(
        self: &Arc<Self>,
        store: &Arc<dyn FolderStore>,
        path: &RelPath,
        answer: NotesAnswer,
        counts: &[KeyCount],
        matched: Vec<(FilledItem, ExerciseVerdict)>,
        to_check: &[FilledItem],
    ) -> Result<Vec<String>, Failure> {
        let known: Vec<String> = counts.iter().map(|count| count.key.clone()).collect();
        match self.complete_note(&**store, path, &answer, &known).await? {
            Outcome::Written => {}
            Outcome::Conflict => {
                return Err(Failure::Unusable(format!(
                    "{path} kept changing while its notes were written"
                )));
            }
            Outcome::Skipped => {
                tracing::info!("{path} was not completed: its notes are not applied");
                return Ok(Vec::new());
            }
        }
        let (state, _) = read_state(&**store).await?;
        let (wrote, added) = self.update_progress(&**store, &state, &answer).await?;
        let mut verdicts = matched;
        verdicts.extend(model_verdicts(to_check, &answer.verdicts));
        let judged = write_verdicts_guarded(&**store, &verdicts).await?;
        let requests: Vec<QueuedRequest> = requests_of(&answer)
            .into_iter()
            .map(|text| QueuedRequest {
                id: (self.deps.new_id)(),
                text,
                source: RequestSource::Conversation,
                attempts: 0,
                error: None,
            })
            .collect();
        self.change_state(&**store, move |fresh| {
            let mut fresh = with_verdicts(fresh, &judged);
            fresh.requests.extend(requests);
            if let Some(wrote) = wrote {
                fresh.agent_focus = wrote.focus;
                fresh.agent_advice = wrote.advice;
            }
            fresh
        })
        .await?;
        Ok(added)
    }

    /// `_complete_note`: the note's notes, unless it is gone, broken or done meanwhile (the
    /// learner's to keep). A front matter that cannot be written makes the pass unusable.
    async fn complete_note(
        &self,
        store: &dyn FolderStore,
        path: &RelPath,
        answer: &NotesAnswer,
        known: &[String],
    ) -> Result<Outcome, Failure> {
        let vocabulary = Value::Seq(Arc::new(
            answer
                .vocabulary
                .iter()
                .map(|word| {
                    mapping(vec![
                        ("term", text(&word.term)),
                        ("meaning", text(&word.meaning)),
                        ("example", text(&word.example)),
                    ])
                })
                .collect(),
        ));
        let updates: Meta = vec![
            ("notes".to_owned(), text("done")),
            ("notes_error".to_owned(), Value::Null),
            ("title".to_owned(), text(&answer.title)),
            ("summary".to_owned(), text(&answer.summary)),
            (
                "topic".to_owned(),
                text(&slugify(&answer.topic, "conversation")),
            ),
            ("mistakes".to_owned(), mistakes(answer, known)),
            ("vocabulary".to_owned(), vocabulary),
            ("requests".to_owned(), texts(&requests_of(answer))),
        ];
        let zone = self.deps.cache.zone();
        let mut problem: Option<FrontMatterError> = None;
        let complete = |text: Option<&str>| -> Option<String> {
            problem = None;
            let text = text?;
            let meta = read_session_meta(path, text, zone).ok().flatten()?;
            if meta.notes == NoteStatus::Done {
                return None;
            }
            match set_keys(text, &updates) {
                Ok(written) => Some(written),
                Err(error) => {
                    problem = Some(error);
                    None
                }
            }
        };
        let outcome = self.guarded(store, path, complete).await?;
        match problem {
            Some(error) => Err(Failure::Unusable(error.to_string())),
            None => Ok(outcome),
        }
    }

    /// `_update_progress`: the progress operations applied; what the agent now owns, and the
    /// goals it added.
    async fn update_progress(
        &self,
        store: &dyn FolderStore,
        state: &NotebookState,
        answer: &NotesAnswer,
    ) -> Result<(Option<AgentWrote>, Vec<String>), FolderError> {
        let wrote = AgentWrote {
            focus: state.agent_focus.clone(),
            advice: state.agent_advice.clone(),
        };
        let mut result: Option<(AgentWrote, HashSet<String>)> = None;
        let apply = |text: Option<&str>| -> Option<String> {
            result = None;
            let outcome = read_progress(text).and_then(|progress| {
                let titles: HashSet<String> = progress
                    .goals
                    .iter()
                    .map(|goal| casefold(&goal.title))
                    .collect();
                let (written, owned) = apply_progress(
                    text,
                    &answer.progress,
                    &wrote,
                    self.today(),
                    (self.deps.now)(),
                )?;
                Ok((written, owned, titles))
            });
            match outcome {
                Ok((written, owned, titles)) => {
                    result = Some((owned, titles));
                    Some(written)
                }
                Err(error) => {
                    self.set_last_error(progress_left_alone(&error.to_string()));
                    tracing::warn!("progress.md was left alone: {error}");
                    None
                }
            }
        };
        let outcome = self
            .guarded(store, &RelPath::new(PROGRESS_FILE), apply)
            .await?;
        let Some((owned, mut before)) = result.filter(|_| outcome == Outcome::Written) else {
            return Ok((None, Vec::new()));
        };
        let mut added = Vec::new();
        for raw in &answer.progress.add_goals {
            let cut: String = strip(raw).chars().take(GOAL_TITLE_MAX).collect();
            let title = strip(&cut);
            if !title.is_empty() && before.insert(casefold(title)) {
                added.push(title.to_owned());
            }
        }
        Ok((Some(owned), added))
    }

    /// `_requests`: every queued request made, in order; failures stay queued (then failed).
    async fn requests(self: &Arc<Self>, store: &Arc<dyn FolderStore>) -> Result<(), JobError> {
        let (state, _) = read_state(&**store).await?;
        for request in state.requests {
            let made = match self.make_requested(store, &request).await {
                Ok(made) => made,
                Err(Failure::Job(error)) => return Err(error),
                Err(Failure::Unusable(message)) => {
                    tracing::warn!(
                        "Material request {} in {} failed: {message}",
                        request.id,
                        store.root().display()
                    );
                    self.set_last_error(sentence(&format!("A material request failed: {message}")));
                    let id = request.id.clone();
                    self.change_state(&**store, move |fresh| request_failed(fresh, &id, &message))
                        .await?;
                    continue;
                }
            };
            let id = request.id.clone();
            self.finish_change(store, move |fresh| {
                let mut fresh = fresh;
                fresh.requests.retain(|queued| queued.id != id);
                record(fresh, made)
            })
            .await?;
        }
        Ok(())
    }

    /// `_make_requested`: a plan for the request, then exercises on its key or a guide.
    async fn make_requested(
        &self,
        store: &Arc<dyn FolderStore>,
        request: &QueuedRequest,
    ) -> Result<Made, Failure> {
        let (state, _) = read_state(&**store).await?;
        let counts = key_counts(&self.deps.cache.session_metas(&**store).await?);
        let avoid: Vec<String> = state
            .deleted
            .iter()
            .map(|created| created.path.clone())
            .collect();
        let profile = self.deps.learner.profile().await?;
        let messages = plan_messages(
            &request.text,
            &profile,
            self.deps.learner.native_language(),
            &counts,
            &avoid,
        );
        let plan = self
            .ask(LlmTask::Material, &messages, MaterialPlan::from_value)
            .await?;
        if plan.kind == MaterialKind::Guide {
            return self.guide(store, &plan, Some(&request.text), None).await;
        }
        let known: Vec<String> = counts.iter().map(|count| count.key.clone()).collect();
        let key = normalise_key(
            &slugify(plan.key.as_deref().unwrap_or(""), &plan.title),
            &known,
        );
        let found = counts.iter().find(|count| count.key == key);
        let label = found.map_or(plan.title.as_str(), |count| count.label.as_str());
        let examples = found.map_or(&[][..], |count| count.examples.as_slice());
        self.exercises(store, &key, label, examples, Some(&request.text), false)
            .await
    }

    /// `_exercises`: a new set at the end of the key's file. `must_exist`: the file is being
    /// continued, so if the learner deleted it meanwhile nothing is written.
    async fn exercises(
        &self,
        store: &Arc<dyn FolderStore>,
        key: &str,
        label: &str,
        examples: &[String],
        request: Option<&str>,
        must_exist: bool,
    ) -> Result<Made, Failure> {
        let profile = self.deps.learner.profile().await?;
        let messages = exercises_messages(
            key,
            label,
            examples,
            &profile,
            self.deps.learner.native_language(),
            request,
        );
        let exercises = self
            .ask(LlmTask::Material, &messages, ExerciseSet::from_value)
            .await?;
        let path = exercises_path(key);
        let mut written: Option<(bool, Vec<ExerciseItemRecord>)> = None;
        let add = |text: Option<&str>| -> Option<String> {
            written = None;
            if text.is_none() && must_exist {
                return None;
            }
            let last = set_numbers(text.unwrap_or(""))
                .into_iter()
                .max()
                .unwrap_or(0);
            // A file whose last set is numbered `i64::MAX` gets no more (ruling).
            let next = last.checked_add(1)?;
            let (new_text, records) = append_set(text, key, &exercises, next, self.today());
            written = Some((text.is_none(), records));
            Some(new_text)
        };
        let outcome = write_step(self.guarded(&**store, &path, add).await)?;
        let Some((is_new, items)) = written.filter(|_| outcome == Outcome::Written) else {
            return Err(Failure::Unusable(format!(
                "{path} was deleted or kept changing while the exercises were written"
            )));
        };
        let created = is_new.then(|| CreatedFile {
            path: path.to_string(),
            kind: MaterialKind::Exercises,
            key: key.to_owned(),
            created: self.today(),
        });
        Ok(Made { created, items })
    }

    /// `_guide`: the guide the plan describes, under a free name in its category.
    async fn guide(
        &self,
        store: &Arc<dyn FolderStore>,
        plan: &MaterialPlan,
        request: Option<&str>,
        key: Option<String>,
    ) -> Result<Made, Failure> {
        let profile = self.deps.learner.profile().await?;
        let messages = guide_messages(plan, &profile, self.deps.learner.native_language(), request);
        let body = self.stream(LlmTask::Material, &messages).await?;
        let category = plan
            .category
            .as_deref()
            .filter(|category| !category.is_empty())
            .unwrap_or("general");
        let today = self.today();
        let text = render_guide(&plan.title, category, &body, request, today);
        let base = guide_path(category, &plan.title);
        let path = free_write(&**store, &base, &text).await?;
        let key = key
            .filter(|key| !key.is_empty())
            .unwrap_or_else(|| slugify(&plan.title, "untitled"));
        Ok(Made {
            created: Some(CreatedFile {
                path: path.to_string(),
                kind: MaterialKind::Guide,
                key,
                created: today,
            }),
            items: Vec::new(),
        })
    }

    /// `_automatic`: with Automatic material on, exercises for recurring mistakes, then a guide
    /// per goal added in this pass; at most `AUTO_ITEMS_PER_CONVERSATION` tries, never what was
    /// deleted.
    async fn automatic(
        self: &Arc<Self>,
        store: &Arc<dyn FolderStore>,
        added: &[String],
    ) -> Result<(), JobError> {
        if !(self.deps.auto_material)().await? {
            return Ok(());
        }
        let existing = existing(&**store).await?;
        let (state, _) = read_state(&**store).await?;
        let state = reconcile(&state, &existing).unwrap_or(state);
        let counts = key_counts(&self.deps.cache.session_metas(&**store).await?);
        let mut makers: Vec<Maker> = exercise_candidates(&state, &counts, &existing)
            .into_iter()
            .map(|count| {
                let exists = existing.contains(&exercises_path(&count.key).to_string());
                Maker::Exercises { count, exists }
            })
            .collect();
        makers.extend(
            added
                .iter()
                .filter(|title| {
                    !was_deleted(&state, MaterialKind::Guide, &slugify(title, "untitled"))
                })
                .map(|title| Maker::Guide {
                    title: title.clone(),
                }),
        );
        for maker in makers.into_iter().take(AUTO_ITEMS_PER_CONVERSATION) {
            let made = match maker {
                Maker::Exercises { count, exists } => {
                    self.auto_exercises(store, &count, exists).await
                }
                Maker::Guide { title } => self.goal_guide(store, &title).await,
            };
            match made {
                Ok(made) => {
                    self.finish_change(store, move |fresh| record(fresh, made))
                        .await?;
                }
                Err(Failure::Job(error)) => return Err(error),
                Err(Failure::Unusable(message)) => {
                    tracing::warn!(
                        "Automatic material in {} failed: {message}",
                        store.root().display()
                    );
                    self.finish_change(store, |fresh| fresh).await?;
                }
            }
        }
        Ok(())
    }

    /// `_auto_exercises`: a set for a recurring mistake.
    async fn auto_exercises(
        &self,
        store: &Arc<dyn FolderStore>,
        count: &KeyCount,
        exists: bool,
    ) -> Result<Made, Failure> {
        self.exercises(
            store,
            &count.key,
            &count.label,
            &count.examples,
            None,
            exists,
        )
        .await
    }

    /// `_goal_guide`: a guide for a goal this pass added, whatever kind the plan names.
    async fn goal_guide(&self, store: &Arc<dyn FolderStore>, title: &str) -> Result<Made, Failure> {
        let (state, _) = read_state(&**store).await?;
        let avoid: Vec<String> = state
            .deleted
            .iter()
            .map(|created| created.path.clone())
            .collect();
        let profile = self.deps.learner.profile().await?;
        let messages = plan_messages(
            &format!("A guide for the learner's new goal: {title}"),
            &profile,
            self.deps.learner.native_language(),
            &[],
            &avoid,
        );
        let plan = self
            .ask(LlmTask::Material, &messages, MaterialPlan::from_value)
            .await?;
        let guide = MaterialPlan {
            kind: MaterialKind::Guide,
            ..plan
        };
        self.guide(store, &guide, None, Some(slugify(title, "untitled")))
            .await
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

    /// Queue what an earlier run left: pending notes, then queued requests.
    async fn recover(&self, root: &Path) -> Result<(), JobError> {
        let store = (self.deps.folders)(root);
        for meta in self.deps.cache.session_metas(&*store).await? {
            if meta.notes == NoteStatus::Pending {
                NoteTaker::enqueue_notes(self, root, meta.path);
            }
        }
        let (state, _) = read_state(&*store).await?;
        if !state.requests.is_empty() {
            NoteTaker::enqueue_requests(self, root);
        }
        Ok(())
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
