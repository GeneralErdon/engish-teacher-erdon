//! One conversation over `/ws/session` (`realtime/session.py`): the learner's turns (typed, or
//! spoken and transcribed), the tutor's streamed replies, and the corrections, which run
//! alongside each reply.
//!
//! A new message interrupts the reply in progress (barge-in), but not the correction of the
//! previous message: that feedback is still useful. Everything stops when the session closes.
//!
//! The state lives under one `std::sync::Mutex`, never held across an await. A reply runs on its
//! own task, stopped softly by a token (it records its partial text and says it was
//! interrupted) or hard by aborting it.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, FixedOffset};
use futures::StreamExt as _;
use futures::future::BoxFuture;
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use vt_contracts::audio::{INPUT_SAMPLE_RATE_HZ, SAMPLE_WIDTH_BYTES};
use vt_contracts::learner::LearnerProfile;
use vt_contracts::speech::SpeechKind;
use vt_contracts::ws::{
    AssistantTextDelta, AssistantTextDone, ClientEvent, Correction, ErrorCode, ErrorEvent,
    InputSource, PROTOCOL_VERSION, ServerEvent, SessionReady, TranscriptFinal, TurnMetrics,
};

use crate::domain::audio::duration_s;
use crate::domain::llm::{ChatMessage, ProviderError, Role};
use crate::domain::notebook::session::SessionRecord;
use crate::domain::speech::{GpuProblem, Recognition, SessionSpeech};
use crate::ports::StorageError;
use crate::ports::llm::ChatModel;
use crate::ports::notebook::SessionNotebook;
use crate::services::learner::LearnerService;
use crate::services::llm::LlmService;
use crate::services::speech::{SpeechService, SpeechServiceError};
use crate::teacher::conversation::{correction_messages, reply_messages};
use crate::teacher::corrections::parse_correction;

/// Messages sent to the model with each reply: enough context, bounded cost.
pub const HISTORY_LIMIT: usize = 20;
/// Shorter recordings are accidental clicks, not speech.
pub const MIN_SPEECH_S: f64 = 0.3;
/// How long a conversation's start waits for the learning folder's memory (a hung drive must not
/// hold up `session.ready`); past it, the tutor starts without.
pub const MEMORY_TIMEOUT: Duration = Duration::from_secs(5);
/// When the conversation ends, corrections still running get this long to finish before its
/// note is written.
pub const CLOSE_GRACE: Duration = Duration::from_secs(10);

/// The socket is gone: nothing more can be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the socket is closed")]
pub struct Closed;

/// Why an event could not be handled; the socket loop drops the connection.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error(transparent)]
    Closed(#[from] Closed),
    /// A settings store failed while the conversation started.
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// Sends one event to the learner's socket.
pub type SendEvent =
    Arc<dyn Fn(ServerEvent) -> BoxFuture<'static, Result<(), Closed>> + Send + Sync>;
/// Sends one chunk of the tutor's voice to the learner's socket.
pub type SendAudio = Arc<dyn Fn(Bytes) -> BoxFuture<'static, Result<(), Closed>> + Send + Sync>;
/// Seconds from a fixed start, as Python's `time.perf_counter`.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;
/// The local time with its offset, as Python's `datetime.now().astimezone()`.
pub type Now = Arc<dyn Fn() -> DateTime<FixedOffset> + Send + Sync>;

/// What a session is built from.
pub struct SessionDeps {
    pub send: SendEvent,
    pub send_audio: SendAudio,
    pub llm: Arc<LlmService>,
    pub learner: Arc<LearnerService>,
    pub speech: Arc<SpeechService>,
    pub notebook: Arc<dyn SessionNotebook>,
    pub clock: Clock,
    pub now: Now,
}

/// What `session.start` settled.
struct Started {
    /// The conversation's: it writes the replies.
    model: Arc<dyn ChatModel>,
    corrections_model: Arc<dyn ChatModel>,
    /// Corrections run on another provider or model than the replies, so their failures are
    /// reported on their own (once): the replies' errors would not show them.
    report_corrections: bool,
    profile: LearnerProfile,
    topic: Option<String>,
    speech: SessionSpeech,
    /// What the learning folder remembers, read once: the tutor's prompt never changes.
    memory: String,
    /// The conversation as it goes, for its note.
    record: Arc<Mutex<SessionRecord>>,
    /// The providers the note-taker keeps off while this conversation is open: the
    /// conversation's and the corrections' (a local GPU serves both during a turn).
    gate_providers: Vec<String>,
}

/// The reply in progress.
struct Reply {
    /// The soft stop: the reply records its partial text and says it was interrupted.
    stop: CancellationToken,
    /// The hard stop.
    task: AbortHandle,
    /// `true` once its task has ended, however it ended.
    ended: watch::Receiver<bool>,
}

impl Reply {
    /// Stop it softly and return once it has stopped.
    async fn stopped(&self) {
        self.stop.cancel();
        let mut ended = self.ended.clone();
        let _ = ended.wait_for(|ended| *ended).await;
    }
}

/// Tells the waiters a task has ended, as it ends or is dropped.
struct Ended(watch::Sender<bool>);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

#[derive(Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "the Python session's own flags"
)]
struct State {
    closing: bool,
    started: Option<Arc<Started>>,
    /// The engine and model transcribing: the session's, until its fallback takes over.
    recognition: Option<Recognition>,
    speak: bool,
    history: Vec<ChatMessage>,
    turns: u64,
    reply: Option<Arc<Reply>>,
    audio: Vec<u8>,
    audio_cut: bool,
    corrections_reported: bool,
    /// Transcriptions: they outlive interruptions, not the session.
    transcriptions: Vec<AbortHandle>,
    /// Corrections in flight: the only work a closing conversation waits for.
    corrections: Vec<AbortHandle>,
}

pub struct ConversationSession {
    /// Itself, for the tasks it starts.
    me: Weak<Self>,
    send: SendEvent,
    #[allow(
        dead_code,
        reason = "the tutor's voice is spoken from Task 11 of milestone 2"
    )]
    send_audio: SendAudio,
    llm: Arc<LlmService>,
    learner: Arc<LearnerService>,
    speech: Arc<SpeechService>,
    notebook: Arc<dyn SessionNotebook>,
    clock: Clock,
    now: Now,
    state: Mutex<State>,
    corrections: TaskTracker,
}

impl ConversationSession {
    #[must_use]
    pub fn new(deps: SessionDeps) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            send: deps.send,
            send_audio: deps.send_audio,
            llm: deps.llm,
            learner: deps.learner,
            speech: deps.speech,
            notebook: deps.notebook,
            clock: deps.clock,
            now: deps.now,
            state: Mutex::new(State::default()),
            corrections: TaskTracker::new(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Apply one client event. `false` once the session is over.
    ///
    /// # Errors
    /// The socket is gone, or a settings store failed while the conversation started.
    pub async fn handle(&self, event: ClientEvent) -> Result<bool, SessionError> {
        match event {
            ClientEvent::SessionStart(start) => {
                self.state().speak = start.speak;
                self.start(start.topic).await?;
            }
            ClientEvent::SessionUpdate(update) => self.state().speak = update.speak,
            ClientEvent::InputText(input) => {
                self.learner_said(input.text, InputSource::Text, None, false)
                    .await?;
            }
            ClientEvent::InputCommit(_) => self.commit_audio().await?,
            ClientEvent::InputInterrupt(_) => self.interrupt().await,
            ClientEvent::SessionEnd(_) => {
                self.close().await;
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn start(&self, topic: Option<String>) -> Result<(), SessionError> {
        let models = self.llm.session_models().await?;
        let profile = self.learner.profile().await?;
        let speech = self
            .speech
            .for_session()
            .await
            .map_err(|error| match error {
                SpeechServiceError::Storage(error) => error,
                other => StorageError::Interrupted(other.to_string()),
            })?;
        let conversation = &models.conversation_task;
        let earlier = self.state().started.clone();
        let (memory, record, gate_providers) = if let Some(earlier) = earlier {
            // Started again: the same conversation, its note and its hold on the provider.
            (
                earlier.memory.clone(),
                Arc::clone(&earlier.record),
                earlier.gate_providers.clone(),
            )
        } else {
            let memory = self.memory().await;
            let record = SessionRecord::new(
                (self.now)(),
                profile.level,
                format!(
                    "{} · {}",
                    conversation.provider_name, conversation.config.model
                ),
            );
            let mut gate_providers = vec![conversation.provider_id.clone()];
            if models.corrections_task.provider_id != conversation.provider_id {
                gate_providers.push(models.corrections_task.provider_id.clone());
            }
            for provider in &gate_providers {
                self.notebook.conversation_opened(provider);
            }
            (memory, Arc::new(Mutex::new(record)), gate_providers)
        };
        let started = Arc::new(Started {
            model: Arc::clone(&models.conversation),
            corrections_model: Arc::clone(&models.corrections),
            report_corrections: models.corrections_differs,
            profile,
            topic,
            speech: speech.clone(),
            memory,
            record,
            gate_providers,
        });
        {
            let mut state = self.state();
            state.started = Some(Arc::clone(&started));
            state.recognition = Some(speech.recognition.clone());
        }
        self.send_event(ServerEvent::SessionReady(SessionReady {
            v: PROTOCOL_VERSION,
            level: started.profile.level,
            provider: conversation.provider_name.clone(),
            model: conversation.config.model.clone(),
        }))
        .await?;
        if let Some(problem) = speech.gpu_problem {
            self.error(
                ErrorCode::SpeechEngineUnavailable,
                gpu_unavailable(problem, speech.gpu_model_label.as_deref()),
            )
            .await?;
        }
        for kind in &speech.missing {
            let what = match kind {
                SpeechKind::Recognition => "speech recognition",
                SpeechKind::Voice => "the tutor's voice",
            };
            self.error(
                ErrorCode::SpeechModelMissing,
                format!(
                    "The chosen model for {what} is not installed: the default is used \
                     meanwhile. Download it, or pick another, in Settings → Voice."
                ),
            )
            .await?;
        }
        Ok(())
    }

    async fn memory(&self) -> String {
        if let Ok(memory) = tokio::time::timeout(MEMORY_TIMEOUT, self.notebook.memory()).await {
            memory
        } else {
            tracing::warn!("The learning folder's memory took too long: the tutor starts without");
            String::new()
        }
    }

    /// Buffer microphone audio until `input.commit`, up to the longest turn; the rest is dropped
    /// and the turn is reported as cut.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "the socket hands over each binary frame as it reads it"
    )]
    pub fn audio(&self, chunk: Bytes) {
        let mut state = self.state();
        let limit_s = state.started.as_ref().map_or_else(
            || self.speech.default_max_turn_s(),
            |started| i64::from(started.speech.max_turn_s),
        );
        let limit = limit_s
            .saturating_mul(i64::try_from(INPUT_SAMPLE_RATE_HZ).unwrap_or(i64::MAX))
            .saturating_mul(i64::try_from(SAMPLE_WIDTH_BYTES).unwrap_or(i64::MAX));
        let room = limit.saturating_sub(i64::try_from(state.audio.len()).unwrap_or(i64::MAX));
        let mut chunk: &[u8] = &chunk;
        if i64::try_from(chunk.len()).unwrap_or(i64::MAX) > room {
            // The limit in bytes is whole samples: trimming to it ends the turn on one.
            state.audio_cut = true;
            chunk = &chunk[..usize::try_from(room.max(0)).unwrap_or(0)];
        }
        state.audio.extend_from_slice(chunk);
    }

    async fn commit_audio(&self) -> Result<(), Closed> {
        let (pcm, _cut, started) = {
            let mut state = self.state();
            let pcm = std::mem::take(&mut state.audio);
            let cut = std::mem::replace(&mut state.audio_cut, false);
            (pcm, cut, state.started.clone())
        };
        if started.is_none() {
            return self.not_started().await;
        }
        #[allow(clippy::cast_possible_truncation, reason = "16 000 Hz")]
        let audio_s = duration_s(pcm.len(), INPUT_SAMPLE_RATE_HZ as u32);
        if audio_s < MIN_SPEECH_S {
            return self
                .error(
                    ErrorCode::AudioTooShort,
                    "Too short: press the mic, speak, then press it again.".to_owned(),
                )
                .await;
        }
        Ok(())
    }

    async fn not_started(&self) -> Result<(), Closed> {
        self.send_event(ServerEvent::ErrorEvent(ErrorEvent {
            v: PROTOCOL_VERSION,
            code: ErrorCode::NotStarted,
            message: "Send session.start first.".to_owned(),
            retryable: false,
        }))
        .await
    }

    async fn error(&self, code: ErrorCode, message: String) -> Result<(), Closed> {
        self.send_event(ServerEvent::ErrorEvent(ErrorEvent {
            v: PROTOCOL_VERSION,
            code,
            message,
            retryable: true,
        }))
        .await
    }

    async fn send_event(&self, event: ServerEvent) -> Result<(), Closed> {
        (self.send)(event).await
    }

    /// Start a turn: interrupt the tutor, then reply and correct in parallel.
    ///
    /// # Errors
    /// The socket is gone.
    pub async fn learner_said(
        &self,
        text: String,
        source: InputSource,
        stt_ms: Option<i64>,
        cut: bool,
    ) -> Result<(), Closed> {
        let (closing, started) = {
            let state = self.state();
            (state.closing, state.started.is_some())
        };
        if closing {
            // The conversation is over: a late transcription starts nothing.
            return Ok(());
        }
        if !started {
            return self.not_started().await;
        }
        self.interrupt().await;
        let (started, turn_id, started_at) = {
            let mut state = self.state();
            let Some(started) = state.started.clone() else {
                return Ok(());
            };
            state.turns += 1;
            let turn_id = format!("t{}", state.turns);
            let started_at = (self.clock)();
            state.history.push(ChatMessage {
                role: Role::User,
                content: text.clone(),
            });
            locked(&started.record).learner(&turn_id, &text, source);
            (started, turn_id, started_at)
        };
        self.send_event(ServerEvent::TranscriptFinal(TranscriptFinal {
            v: PROTOCOL_VERSION,
            turn_id: turn_id.clone(),
            text: text.clone(),
            source,
            stt_ms,
            cut,
        }))
        .await?;
        let Some(me) = self.me.upgrade() else {
            return Ok(());
        };
        // Swapped, not awaited: a turn landing together with this one must not leave a reply
        // running that nothing would cancel.
        let previous = {
            let mut state = self.state();
            if state.closing {
                // It closed while this turn was being announced: no reply, no correction.
                return Ok(());
            }
            // The session as it is now: a restart during the announcement answers on its models.
            let started = state.started.clone().unwrap_or(started);
            let reply =
                Arc::clone(&me).spawn_reply(Arc::clone(&started), turn_id.clone(), started_at);
            let correction = self.corrections.spawn(logged({
                let me = Arc::clone(&me);
                async move {
                    me.run_correction(&started, &turn_id, &text, started_at)
                        .await
                }
            }));
            state.corrections.retain(|task| !task.is_finished());
            state.corrections.push(correction.abort_handle());
            state.reply.replace(reply)
        };
        if let Some(previous) = previous {
            previous.stop.cancel();
        }
        Ok(())
    }

    /// Stop the reply in progress, if any; its partial text stays in the history.
    pub async fn interrupt(&self) {
        let reply = self.state().reply.clone();
        if let Some(reply) = reply {
            reply.stopped().await;
            let mut state = self.state();
            // A reply another turn swapped in meanwhile stays the one to stop.
            if state
                .reply
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &reply))
            {
                state.reply = None;
            }
        }
    }

    /// End the conversation: stop the reply and any transcription, give corrections in flight
    /// [`CLOSE_GRACE`] to finish, then save its note and let the providers go. Safe to call
    /// twice (`session.end`, then the socket).
    pub async fn close(&self) {
        {
            let mut state = self.state();
            if state.closing {
                return;
            }
            state.closing = true;
        }
        self.interrupt().await;
        // Transcriptions: whatever they hear now is dropped anyway.
        for task in std::mem::take(&mut self.state().transcriptions) {
            task.abort();
        }
        self.corrections.close();
        let _ = tokio::time::timeout(CLOSE_GRACE, self.corrections.wait()).await;
        let (reply, corrections, started) = {
            let mut state = self.state();
            (
                state.reply.take(),
                std::mem::take(&mut state.corrections),
                state.started.clone(),
            )
        };
        if let Some(reply) = reply {
            reply.task.abort();
        }
        for task in corrections {
            task.abort();
        }
        if let Some(started) = started {
            let record = locked(&started.record).clone();
            let notebook = Arc::clone(&self.notebook);
            // It runs to the end even if this close is cancelled meanwhile.
            let _ = tokio::spawn(async move { notebook.save_session(record).await }).await;
            for provider in &started.gate_providers {
                self.notebook.conversation_closed(provider);
            }
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "milliseconds of one turn; Python's round() to an int"
    )]
    fn elapsed_ms(&self, since: f64) -> i64 {
        (((self.clock)() - since) * 1000.0).round_ties_even() as i64
    }

    /// The reply's task, started.
    fn spawn_reply(
        self: Arc<Self>,
        started: Arc<Started>,
        turn_id: String,
        since: f64,
    ) -> Arc<Reply> {
        let stop = CancellationToken::new();
        let (ended, waiting) = watch::channel(false);
        let task = tokio::spawn(logged({
            let stop = stop.clone();
            let ended = Ended(ended);
            async move {
                let _ended = ended;
                self.run_reply(&started, &turn_id, since, &stop).await
            }
        }));
        Arc::new(Reply {
            stop,
            task: task.abort_handle(),
            ended: waiting,
        })
    }

    async fn run_reply(
        &self,
        started: &Started,
        turn_id: &str,
        since: f64,
        stop: &CancellationToken,
    ) -> Result<(), Closed> {
        if stop.is_cancelled() {
            // Stopped before it began: nothing was said, nothing to report.
            return Ok(());
        }
        let history: Vec<ChatMessage> = {
            let state = self.state();
            let from = state.history.len().saturating_sub(HISTORY_LIMIT);
            state.history[from..].to_vec()
        };
        let messages = reply_messages(
            &history,
            &started.profile,
            started.topic.as_deref(),
            &started.memory,
        );
        let mut stream = started.model.stream(messages, None);
        let mut parts = String::new();
        let mut first_token_ms = None;
        loop {
            let Some(next) = until_stopped(stop, stream.next()).await else {
                return self.reply_stopped(started, turn_id, &parts).await;
            };
            match next {
                None => break,
                Some(Err(error)) => {
                    // Nothing of a failed reply is kept: not in the history, not in the note.
                    let _ = until_stopped(
                        stop,
                        self.error(ErrorCode::LlmFailed, error.message.clone()),
                    )
                    .await
                    .transpose()?;
                    return Ok(());
                }
                Some(Ok(chunk)) => {
                    if first_token_ms.is_none() {
                        first_token_ms = Some(self.elapsed_ms(since));
                    }
                    parts.push_str(&chunk);
                    let delta = ServerEvent::AssistantTextDelta(AssistantTextDelta {
                        v: PROTOCOL_VERSION,
                        turn_id: turn_id.to_owned(),
                        text: chunk,
                    });
                    match until_stopped(stop, self.send_event(delta)).await {
                        None => return self.reply_stopped(started, turn_id, &parts).await,
                        Some(Err(closed)) => {
                            // The socket went away mid-reply: what the tutor said so far is
                            // still the conversation's.
                            self.remember_reply(started, turn_id, &parts, true);
                            return Err(closed);
                        }
                        Some(Ok(())) => {}
                    }
                }
            }
        }
        let reply_ms = self.elapsed_ms(since);
        self.remember_reply(started, turn_id, &parts, false);
        let done = ServerEvent::AssistantTextDone(AssistantTextDone {
            v: PROTOCOL_VERSION,
            turn_id: turn_id.to_owned(),
            text: parts,
            interrupted: false,
        });
        if until_stopped(stop, self.send_event(done))
            .await
            .transpose()?
            .is_none()
        {
            return Ok(());
        }
        let metrics = ServerEvent::TurnMetrics(TurnMetrics {
            v: PROTOCOL_VERSION,
            turn_id: turn_id.to_owned(),
            first_token_ms,
            reply_ms,
            first_audio_ms: None,
        });
        until_stopped(stop, self.send_event(metrics))
            .await
            .transpose()?;
        Ok(())
    }

    /// The reply was stopped: what it said is kept as interrupted, and the learner told so
    /// (the socket may already be gone).
    async fn reply_stopped(
        &self,
        started: &Started,
        turn_id: &str,
        parts: &str,
    ) -> Result<(), Closed> {
        self.remember_reply(started, turn_id, parts, true);
        let _ = self
            .send_event(ServerEvent::AssistantTextDone(AssistantTextDone {
                v: PROTOCOL_VERSION,
                turn_id: turn_id.to_owned(),
                text: parts.to_owned(),
                interrupted: true,
            }))
            .await;
        Ok(())
    }

    fn remember_reply(&self, started: &Started, turn_id: &str, parts: &str, interrupted: bool) {
        if parts.is_empty() {
            return;
        }
        self.state().history.push(ChatMessage {
            role: Role::Assistant,
            content: parts.to_owned(),
        });
        locked(&started.record).tutor(turn_id, parts, interrupted);
    }

    async fn run_correction(
        &self,
        started: &Started,
        turn_id: &str,
        text: &str,
        since: f64,
    ) -> Result<(), Closed> {
        let messages = correction_messages(text, &started.profile, self.learner.native_language());
        let mut stream = started.corrections_model.stream(messages, None);
        let mut raw = String::new();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(chunk) => raw.push_str(&chunk),
                Err(error) => {
                    // The conversation goes on without feedback for this message.
                    tracing::warn!("No correction for turn {turn_id}: {error}");
                    return self.corrections_failed(started, &error).await;
                }
            }
        }
        let (corrected, items) = match parse_correction(&raw, text) {
            Ok(parsed) => parsed,
            Err(error) => {
                // The model's answer, not the settings: nothing for the learner to fix.
                tracing::warn!("No correction for turn {turn_id}: {error}");
                return Ok(());
            }
        };
        locked(&started.record).correction(turn_id, &corrected, &items);
        self.send_event(ServerEvent::Correction(Correction {
            v: PROTOCOL_VERSION,
            turn_id: turn_id.to_owned(),
            corrected,
            items,
            latency_ms: self.elapsed_ms(since),
        }))
        .await
    }

    /// Tell the learner once per conversation that corrections are off, and where to fix it,
    /// when they run on their own provider or model.
    async fn corrections_failed(
        &self,
        started: &Started,
        error: &ProviderError,
    ) -> Result<(), Closed> {
        {
            let mut state = self.state();
            if !started.report_corrections || state.corrections_reported {
                return Ok(());
            }
            // Before sending: two failures at once report once.
            state.corrections_reported = true;
        }
        self.error(
            ErrorCode::CorrectionsFailed,
            format!(
                "Corrections are unavailable: {} Check the Corrections task in Settings → \
                 Language model.",
                error.message
            ),
        )
        .await
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `future`'s output, or `None` once `stop` is cancelled (checked first).
async fn until_stopped<T>(stop: &CancellationToken, future: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        () = stop.cancelled() => None,
        value = future => Some(value),
    }
}

/// A background task whose failure, after the socket went away, has no one to tell: noted
/// quietly.
async fn logged(task: impl Future<Output = Result<(), Closed>>) {
    if let Err(error) = task.await {
        tracing::debug!("A background task ended with {error:?}");
    }
}

/// Why whisper.cpp (GPU), the chosen engine, does not transcribe the conversation that starts,
/// and what to do. Only it can be unavailable: Speaches is what stands in for it.
fn gpu_unavailable(problem: GpuProblem, model_label: Option<&str>) -> String {
    match problem {
        GpuProblem::Stopped => "whisper.cpp (GPU) is not running: Speaches transcribes this \
                                conversation. Start it with `just voice gpu`, or choose Speaches \
                                in Settings → Voice."
            .to_owned(),
        GpuProblem::NoModelsDir => "whisper.cpp (GPU) needs VT_SPEECH_MODELS_DIR, the models \
                                    folder it shares with the api: Speaches transcribes this \
                                    conversation (see docs/configuration.md)."
            .to_owned(),
        GpuProblem::NoModel => "No whisper.cpp (GPU) model is downloaded: Speaches transcribes \
                                this conversation. Download one in Settings → Voice, or run \
                                `just voice gpu`."
            .to_owned(),
        GpuProblem::LoadFailed => format!(
            "whisper.cpp (GPU) could not load {}, perhaps for lack of GPU memory: Speaches \
             transcribes this conversation. Choose a smaller GPU model in Settings → Voice.",
            model_label.unwrap_or("None")
        ),
    }
}
