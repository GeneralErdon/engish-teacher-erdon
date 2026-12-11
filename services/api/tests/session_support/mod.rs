//! Fakes and helpers shared by the conversation session's tests (`session_turns`, and later
//! `session_audio` and `session_close`): the Python fixtures of `tests/unit/test_session.py`,
//! with the same defaults.
//!
//! - [`ScriptedChat`] is `ScriptedChat`: it answers reply prompts with its chunks and correction
//!   prompts with its correction, and can hold, fail and take its time. [`Models`] is the
//!   `models` fixture and its factory: one scripted model per model name, and every config built
//!   (`built`).
//! - [`FakeStt`], [`FakeGpu`] and [`FakeTts`] are the Python fakes of the same names. With
//!   [`SavedSpeech`] (`SavedSpeech`), [`FakeSpeaches`] and [`ModelsFolder`] (Python's autospec
//!   mocks of `SpeachesServer` and `HfModelFiles`) they build a real `SpeechService`. Python
//!   replaced `for_session` with an `AsyncMock` to put a conversation on the GPU or to report a
//!   missing model; here the saved settings and the fakes' contents lead the real service there
//!   ([`Fixture::put_on_the_gpu`], [`Fixture::save_missing_models`]).
//! - [`FakeNotebook`] is `FakeNotebook`: the learning folder as the session sees it, every call
//!   logged in order. `GateOnlyNotebook`, milestone 2's stand-in, runs over a real
//!   `ProviderGate` ([`Fixture::gate_only_notebook`]).
//! - [`Socket`] records what the session sends, as the `events` and `audio` fixtures and
//!   `FakeSocket` did, and both in the one order they went out ([`Frame`]): it can yield on each
//!   send (`send_yields`), be gone, or hold a frame of one kind until released.
//! - [`VirtualClock`] is the session's clock on tokio's paused clock: where Python ticked 100 ms
//!   per read, the fakes here move the paused clock to set times, so each latency is known
//!   whatever order the tasks read the clock in.
//!
//! Every test runs on a paused clock (`#[tokio::test(start_paused = true)]`): a wait the session
//! makes (the memory's 5 s, the close's 10 s grace) passes as soon as nothing else can run, and
//! [`within`] turns a hang into a failure.
//!
//! The settings stores and the log capture are milestone 1's (`super::support`). The speech
//! fakes are written here rather than taken from `speech_service_support`: the session's tests
//! need Python's `test_session.py` fakes, which hold, count what came back and speak word by
//! word.

#![allow(dead_code, reason = "each test target uses part of the fakes")]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, FixedOffset};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt as _};
use tokio::sync::watch;
use tokio::time::Instant;
use vt_api::domain::llm::{
    ChatMessage, LlmConfig, ProviderConfig, ProviderError, ProviderErrorReason, RegisteredProvider,
    Role, SavedLlmSettings, TaskAssignment, environment_config,
};
use vt_api::domain::notebook::session::{SessionRecord, Turn};
use vt_api::domain::speech::{SpeechError, SpeechSettingsError, VoiceChoice};
use vt_api::ports::StorageError;
use vt_api::ports::llm::{ChatModel, ChatModelFactory};
use vt_api::ports::notebook::SessionNotebook;
use vt_api::ports::speech::{
    DownloadFailure, GpuSpeechToText, ModelFiles, SpeechModelServer, SpeechSettingsRepository,
    SpeechToText, TextToSpeech,
};
use vt_api::realtime::session::{
    Closed, ConversationSession, SendAudio, SendEvent, SessionDeps, SessionError,
};
use vt_api::secret::Secret;
use vt_api::services::learner::LearnerService;
use vt_api::services::llm::{LlmDeps, LlmService};
use vt_api::services::provider_gate::ProviderGate;
use vt_api::services::session_notebook::GateOnlyNotebook;
use vt_api::services::speech::{SpeechDeps, SpeechService};
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfile};
use vt_contracts::llm::{LlmTask, ProviderKind};
use vt_contracts::speech::{
    DownloadProgress, ModelStatus, SpeechMode, SpeechSettings, SttEngine, Voice,
};
use vt_contracts::ws::{
    AssistantAudioDone, AssistantAudioStarted, AssistantTextDelta, AssistantTextDone, ClientEvent,
    Correction, CorrectionItem, CorrectionKind, ErrorCode, ErrorEvent, InputCommit, InputInterrupt,
    InputSource, InputText, PROTOCOL_VERSION, ServerEvent, SessionEnd, SessionReady, SessionStart,
    SessionUpdate, TranscriptFinal, TurnMetrics,
};

use super::support::{
    BrokenStore, Logs, MemoryLearnerRepository, MemoryRepository, capture_into, sequential_ids,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("a fake's lock")
}

// ---------------------------------------------------------------- waiting

/// How long (on the paused clock) a test waits for something the session should do before
/// calling it hung: longer than any wait of the session's own (the close's 10 s grace).
pub const LIMIT: Duration = Duration::from_mins(1);

/// `future`, or a panic naming `what` once [`LIMIT`] has passed on the runtime's clock.
pub async fn within<F: Future>(what: &str, future: F) -> F::Output {
    tokio::time::timeout(LIMIT, future)
        .await
        .unwrap_or_else(|_| panic!("{what} did not happen within {LIMIT:?}"))
}

/// Lets every task that can run do so, without moving the clock (Python's `_settle`: 50 turns
/// of the event loop).
pub async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

/// An `asyncio.Event`: unset until [`Signal::set`], and set for good.
#[derive(Clone)]
pub struct Signal(Arc<watch::Sender<bool>>);

impl Default for Signal {
    fn default() -> Self {
        Self::new()
    }
}

impl Signal {
    pub fn new() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }

    pub fn set(&self) {
        self.0.send_replace(true);
    }

    pub fn is_set(&self) -> bool {
        *self.0.borrow()
    }

    /// Returns once set (at once if it is).
    pub async fn wait(&self) {
        let mut set = self.0.subscribe();
        let _ = set.wait_for(|set| *set).await;
    }
}

/// A count that tests can wait on.
#[derive(Clone)]
pub struct Counter(Arc<watch::Sender<usize>>);

impl Default for Counter {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(0)))
    }
}

impl Counter {
    pub fn bump(&self) {
        self.0.send_modify(|count| *count += 1);
    }

    pub fn get(&self) -> usize {
        *self.0.borrow()
    }

    /// Returns once the count is at least `count`, or panics after [`LIMIT`].
    pub async fn reached(&self, count: usize, what: &str) {
        let mut seen = self.0.subscribe();
        within(what, async {
            let _ = seen.wait_for(|seen| *seen >= count).await;
        })
        .await;
    }
}

/// Bumps `counter` when dropped while armed: a wait that was cancelled.
struct CountIfCancelled<'a> {
    counter: &'a Counter,
    armed: bool,
}

impl<'a> CountIfCancelled<'a> {
    const fn new(counter: &'a Counter) -> Self {
        Self {
            counter,
            armed: true,
        }
    }

    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for CountIfCancelled<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.counter.bump();
        }
    }
}

// ---------------------------------------------------------------- the clock

/// The session's clock (`time.perf_counter`) on tokio's paused clock: seconds since the
/// fixture was made. The fakes move it to set times ([`VirtualClock::advance_to`]), to the
/// nanosecond, so a latency is exactly what the test chose.
#[derive(Clone, Copy)]
pub struct VirtualClock {
    base: Instant,
}

impl VirtualClock {
    /// Call on a paused runtime.
    pub fn new() -> Self {
        Self {
            base: Instant::now(),
        }
    }

    pub fn elapsed(&self) -> Duration {
        Instant::now() - self.base
    }

    /// What the session reads.
    pub fn now_s(&self) -> f64 {
        self.elapsed().as_secs_f64()
    }

    /// The clock to give the session.
    pub fn clock(&self) -> Arc<dyn Fn() -> f64 + Send + Sync> {
        let clock = *self;
        Arc::new(move || clock.now_s())
    }

    /// Moves the paused clock to `at` after the base, if it is not there yet.
    pub async fn advance_to(&self, at: Duration) {
        let target = self.base + at;
        let now = Instant::now();
        if target > now {
            tokio::time::advance(target - now).await;
        }
    }
}

impl Default for VirtualClock {
    fn default() -> Self {
        Self::new()
    }
}

/// The session's `now()`: when every test conversation starts (Python's `STARTED`).
pub fn started() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-12-01T18:30:00+00:00").expect("a timestamp")
}

// ---------------------------------------------------------------- values

/// `VT_LLM_MODEL`: the conversation's model while nothing is saved.
pub const ENV_MODEL: &str = "gpt-oss:120b";
pub const ENV_PROVIDER: &str = "Ollama Cloud (environment)";

/// Test keys are built at runtime: secret scanners flag key-like literals.
pub fn env_key() -> String {
    format!("{}env0", "fake".repeat(3))
}

pub fn work_key() -> String {
    format!("{}work", "fake".repeat(3))
}

pub fn corrections_key() -> String {
    format!("{}corr", "fake".repeat(3))
}

pub fn grader_key() -> String {
    format!("{}grad", "fake".repeat(3))
}

/// The marker of a correction prompt (`teacher/prompts.py`'s `CORRECTIONS`).
pub const CORRECTION_MARKER: &str = "corrections as JSON";

/// `ScriptedChat`'s reply, whole.
pub const REPLY: &str = "Nice! What did you do?";
/// `ScriptedChat`'s reply, as it streams.
pub const REPLY_CHUNKS: [&str; 2] = ["Nice", "! What did you do?"];

/// `CORRECTION`: what `ScriptedChat` answers a correction prompt with.
pub const CORRECTION: &str = concat!(
    r#"{"corrected": "I went to the beach", "items": [{"original": "have went", "#,
    r#""suggestion": "went", "kind": "grammar", "explanation": "Pasado simple."}]}"#,
);
pub const CORRECTED: &str = "I went to the beach";

/// `HAIKU_CORRECTION`.
pub const HAIKU_CORRECTION: &str = concat!(
    r#"{"corrected": "I went to the beach yesterday", "items": [{"original": "have went", "#,
    r#""suggestion": "went", "kind": "grammar", "explanation": "Haiku lo corrige."}]}"#,
);
pub const HAIKU_CORRECTED: &str = "I went to the beach yesterday";

/// `NOTHING_TO_FIX`.
pub const NOTHING_TO_FIX: &str = r#"{"corrected": "I like the sea", "items": []}"#;

/// `CORRECTION`'s one item, as the session parses it (Python's `ITEM`).
pub fn item() -> CorrectionItem {
    CorrectionItem {
        original: "have went".to_owned(),
        suggestion: "went".to_owned(),
        kind: CorrectionKind::Grammar,
        explanation: "Pasado simple.".to_owned(),
    }
}

/// `HAIKU_CORRECTION`'s one item.
pub fn haiku_item() -> CorrectionItem {
    CorrectionItem {
        explanation: "Haiku lo corrige.".to_owned(),
        ..item()
    }
}

/// Python's `_rejected()`.
pub fn rejected() -> ProviderError {
    ProviderError {
        reason: ProviderErrorReason::Auth,
        message: "The provider rejected the API key.".to_owned(),
    }
}

pub fn provider_error(reason: ProviderErrorReason, message: &str) -> ProviderError {
    ProviderError {
        reason,
        message: message.to_owned(),
    }
}

/// A provider the user registered.
pub fn registered(
    id: &str,
    name: &str,
    kind: ProviderKind,
    base_url: &str,
    key: &str,
) -> RegisteredProvider {
    RegisteredProvider {
        id: id.to_owned(),
        name: name.to_owned(),
        kind,
        base_url: base_url.to_owned(),
        api_key: Secret::new(key.to_owned()),
        from_environment: false,
    }
}

/// `WORK`: a registered provider whose key serves two models, "sonnet" and "haiku".
pub fn work() -> RegisteredProvider {
    registered(
        "work",
        "Anthropic at work",
        ProviderKind::Anthropic,
        "https://api.anthropic.com",
        &work_key(),
    )
}

/// `GRADER`: Corrections' own provider in the audit tests.
pub fn grader() -> RegisteredProvider {
    registered(
        "grader",
        "OpenAI",
        ProviderKind::Openai,
        "https://api.openai.com/v1",
        &grader_key(),
    )
}

pub fn assignment(provider_id: &str, model: &str) -> TaskAssignment {
    TaskAssignment {
        provider_id: provider_id.to_owned(),
        model: model.to_owned(),
    }
}

/// Saved LLM settings of `providers` and `tasks`.
pub fn saved_llm(
    providers: Vec<RegisteredProvider>,
    tasks: &[(LlmTask, TaskAssignment)],
) -> SavedLlmSettings {
    SavedLlmSettings {
        providers,
        tasks: tasks.iter().cloned().collect::<BTreeMap<_, _>>(),
    }
}

/// `CORRECTIONS_FAILED`, for `error`'s message (Python's `_reported`).
pub fn corrections_failed(error: &ProviderError) -> ErrorEvent {
    ErrorEvent {
        v: PROTOCOL_VERSION,
        code: ErrorCode::CorrectionsFailed,
        message: format!(
            "Corrections are unavailable: {} Check the Corrections task in Settings → Language \
             model.",
            error.message
        ),
        retryable: true,
    }
}

/// `CORRECTIONS_FAILED`: the key rejected.
pub fn corrections_failed_rejected() -> ErrorEvent {
    corrections_failed(&rejected())
}

/// Whether `messages` ask for a correction (Python's `_is_correction_prompt`).
pub fn is_correction_prompt(messages: &[ChatMessage]) -> bool {
    messages
        .first()
        .is_some_and(|first| first.content.contains(CORRECTION_MARKER))
}

pub fn user(text: &str) -> ChatMessage {
    ChatMessage {
        role: Role::User,
        content: text.to_owned(),
    }
}

pub fn assistant(text: &str) -> ChatMessage {
    ChatMessage {
        role: Role::Assistant,
        content: text.to_owned(),
    }
}

/// The `VT_LLM_*` variables: Ollama Cloud with [`ENV_MODEL`] (Python's `llm` fixture).
pub fn environment() -> LlmConfig {
    environment_config(
        ProviderKind::OllamaCloud,
        "https://ollama.com",
        ENV_MODEL,
        Secret::new(env_key()),
        None,
    )
}

/// The learner's profile while nothing is saved: B1, explanations in the native language.
pub fn learner_environment() -> LearnerProfile {
    LearnerProfile {
        level: CefrLevel::B1,
        explanations: ExplanationLanguage::Native,
    }
}

/// `VT_LEARNER_L1`.
pub const NATIVE_LANGUAGE: &str = "es";

// ---------------------------------------------------------------- client events

pub fn start() -> ClientEvent {
    ClientEvent::SessionStart(SessionStart {
        v: PROTOCOL_VERSION,
        topic: None,
        speak: false,
    })
}

pub fn start_speaking() -> ClientEvent {
    ClientEvent::SessionStart(SessionStart {
        v: PROTOCOL_VERSION,
        topic: None,
        speak: true,
    })
}

pub fn start_on(topic: &str) -> ClientEvent {
    ClientEvent::SessionStart(SessionStart {
        v: PROTOCOL_VERSION,
        topic: Some(topic.to_owned()),
        speak: false,
    })
}

pub fn update(speak: bool) -> ClientEvent {
    ClientEvent::SessionUpdate(SessionUpdate {
        v: PROTOCOL_VERSION,
        speak,
    })
}

pub fn text(text: &str) -> ClientEvent {
    ClientEvent::InputText(InputText {
        v: PROTOCOL_VERSION,
        text: text.to_owned(),
    })
}

pub fn commit() -> ClientEvent {
    ClientEvent::InputCommit(InputCommit {
        v: PROTOCOL_VERSION,
    })
}

pub fn interrupt() -> ClientEvent {
    ClientEvent::InputInterrupt(InputInterrupt {
        v: PROTOCOL_VERSION,
    })
}

pub fn end() -> ClientEvent {
    ClientEvent::SessionEnd(SessionEnd {
        v: PROTOCOL_VERSION,
    })
}

// ---------------------------------------------------------------- server events

pub fn ready(level: CefrLevel, provider: &str, model: &str) -> ServerEvent {
    ServerEvent::SessionReady(SessionReady {
        v: PROTOCOL_VERSION,
        level,
        provider: provider.to_owned(),
        model: model.to_owned(),
    })
}

/// `session.ready` while nothing is saved.
pub fn ready_on_the_environment() -> ServerEvent {
    ready(CefrLevel::B1, ENV_PROVIDER, ENV_MODEL)
}

/// A typed turn's `transcript.final`.
pub fn typed(turn_id: &str, text: &str) -> TranscriptFinal {
    TranscriptFinal {
        v: PROTOCOL_VERSION,
        turn_id: turn_id.to_owned(),
        text: text.to_owned(),
        source: InputSource::Text,
        stt_ms: None,
        cut: false,
    }
}

pub fn done(turn_id: &str, text: &str, interrupted: bool) -> AssistantTextDone {
    AssistantTextDone {
        v: PROTOCOL_VERSION,
        turn_id: turn_id.to_owned(),
        text: text.to_owned(),
        interrupted,
    }
}

pub fn error_event(code: ErrorCode, message: &str) -> ErrorEvent {
    ErrorEvent {
        v: PROTOCOL_VERSION,
        code,
        message: message.to_owned(),
        retryable: true,
    }
}

/// `not_started`, the one error that is not retryable.
pub fn not_started() -> ErrorEvent {
    ErrorEvent {
        v: PROTOCOL_VERSION,
        code: ErrorCode::NotStarted,
        message: "Send session.start first.".to_owned(),
        retryable: false,
    }
}

// ---------------------------------------------------------------- the socket

/// The WebSocket under a session, as `ws.py`'s `send` sees it, recording every event and audio
/// chunk sent.
///
/// - With [`Socket::set_yields`], each send lets other tasks run before it lands (Python's
///   `send_yields`), as a real socket can.
/// - Once [`Socket::set_gone`], every send fails with `Closed`, as for a client that went
///   away; what was refused is kept apart ([`Socket::refused`]).
/// - [`Socket::hold`] makes the next send of an event of one type wait for [`Socket::release`]:
///   the frame is on its way when something else happens ([`Socket::held`] is set meanwhile).
/// - [`Socket::frames`] keeps events and audio in the one order they were sent in.
/// - [`Socket::set_audio_delay`] makes each audio chunk take longer to send than an event, as a
///   chunk of the voice is bigger than an event.
pub struct Socket {
    events: Mutex<Vec<ServerEvent>>,
    refused: Mutex<Vec<ServerEvent>>,
    audio: Mutex<Vec<Bytes>>,
    frames: Mutex<Vec<Frame>>,
    yields: AtomicBool,
    audio_delay: AtomicUsize,
    gone: AtomicBool,
    hold: Mutex<Option<&'static str>>,
    held: Mutex<Signal>,
    release: Mutex<Signal>,
    /// Events and audio chunks sent, refused ones included.
    pub sends: Counter,
}

impl Socket {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            refused: Mutex::new(Vec::new()),
            audio: Mutex::new(Vec::new()),
            frames: Mutex::new(Vec::new()),
            yields: AtomicBool::new(false),
            audio_delay: AtomicUsize::new(0),
            gone: AtomicBool::new(false),
            hold: Mutex::new(None),
            held: Mutex::new(Signal::new()),
            release: Mutex::new(Signal::new()),
            sends: Counter::default(),
        })
    }

    pub fn set_yields(&self, yields: bool) {
        self.yields.store(yields, Ordering::SeqCst);
    }

    /// Each audio chunk lets other tasks run `yields` more times before it lands.
    pub fn set_audio_delay(&self, yields: usize) {
        self.audio_delay.store(yields, Ordering::SeqCst);
    }

    pub fn set_gone(&self, gone: bool) {
        self.gone.store(gone, Ordering::SeqCst);
    }

    /// The next event of type `tag` (`"transcript.final"`, ...) waits for [`Socket::release`].
    pub fn hold(&self, tag: &'static str) {
        *lock(&self.hold) = Some(tag);
        *lock(&self.held) = Signal::new();
        *lock(&self.release) = Signal::new();
    }

    /// Set once the held event's send waits.
    pub fn held(&self) -> Signal {
        lock(&self.held).clone()
    }

    pub fn release(&self) {
        lock(&self.release).set();
    }

    /// The send to give the session.
    pub fn send(self: &Arc<Self>) -> SendEvent {
        let socket = Arc::clone(self);
        Arc::new(
            move |event: ServerEvent| -> BoxFuture<'static, Result<(), Closed>> {
                let socket = Arc::clone(&socket);
                async move { socket.deliver(event).await }.boxed()
            },
        )
    }

    /// The audio send to give the session.
    pub fn send_audio(self: &Arc<Self>) -> SendAudio {
        let socket = Arc::clone(self);
        Arc::new(
            move |pcm: Bytes| -> BoxFuture<'static, Result<(), Closed>> {
                let socket = Arc::clone(&socket);
                async move {
                    if socket.yields.load(Ordering::SeqCst) {
                        tokio::task::yield_now().await;
                    }
                    for _ in 0..socket.audio_delay.load(Ordering::SeqCst) {
                        tokio::task::yield_now().await;
                    }
                    let result = if socket.gone.load(Ordering::SeqCst) {
                        Err(Closed)
                    } else {
                        lock(&socket.frames).push(Frame::Audio(pcm.clone()));
                        lock(&socket.audio).push(pcm);
                        Ok(())
                    };
                    socket.sends.bump();
                    result
                }
                .boxed()
            },
        )
    }

    async fn deliver(&self, event: ServerEvent) -> Result<(), Closed> {
        let held = {
            let mut hold = lock(&self.hold);
            if *hold == Some(event.tag()) {
                *hold = None;
                Some((lock(&self.held).clone(), lock(&self.release).clone()))
            } else {
                None
            }
        };
        if let Some((held, release)) = held {
            held.set();
            release.wait().await;
        }
        if self.yields.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        let result = if self.gone.load(Ordering::SeqCst) {
            lock(&self.refused).push(event);
            Err(Closed)
        } else {
            lock(&self.frames).push(Frame::Event(event.clone()));
            lock(&self.events).push(event);
            Ok(())
        };
        self.sends.bump();
        result
    }

    /// Every event and audio chunk sent, in the order they were sent.
    pub fn frames(&self) -> Vec<Frame> {
        lock(&self.frames).clone()
    }

    /// Every event sent, in order.
    pub fn events(&self) -> Vec<ServerEvent> {
        lock(&self.events).clone()
    }

    /// How many events were sent so far.
    pub fn sent(&self) -> usize {
        lock(&self.events).len()
    }

    /// The events sent after the first `from`.
    pub fn events_from(&self, from: usize) -> Vec<ServerEvent> {
        lock(&self.events)[from..].to_vec()
    }

    /// Events the session tried to send once the socket was gone.
    pub fn refused(&self) -> Vec<ServerEvent> {
        lock(&self.refused).clone()
    }

    pub fn audio(&self) -> Vec<Bytes> {
        lock(&self.audio).clone()
    }

    /// The types of the events sent, in order.
    pub fn tags(&self) -> Vec<&'static str> {
        lock(&self.events).iter().map(ServerEvent::tag).collect()
    }

    pub fn transcripts(&self) -> Vec<TranscriptFinal> {
        transcripts(&self.events())
    }

    pub fn deltas(&self) -> Vec<AssistantTextDelta> {
        deltas(&self.events())
    }

    pub fn dones(&self) -> Vec<AssistantTextDone> {
        dones(&self.events())
    }

    pub fn corrections(&self) -> Vec<Correction> {
        corrections(&self.events())
    }

    pub fn metrics(&self) -> Vec<TurnMetrics> {
        metrics(&self.events())
    }

    pub fn errors(&self) -> Vec<ErrorEvent> {
        errors(&self.events())
    }

    pub fn audio_started(&self) -> Vec<AssistantAudioStarted> {
        audio_started(&self.events())
    }

    pub fn audio_done(&self) -> Vec<AssistantAudioDone> {
        audio_done(&self.events())
    }
}

/// One frame the session sent: an event (a text frame) or a chunk of the tutor's voice (a binary
/// frame).
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Event(ServerEvent),
    Audio(Bytes),
}

/// The events of one kind, in order (Python's `_of`).
macro_rules! of_kind {
    ($name:ident, $variant:ident, $kind:ty) => {
        pub fn $name(events: &[ServerEvent]) -> Vec<$kind> {
            events
                .iter()
                .filter_map(|event| match event {
                    ServerEvent::$variant(inner) => Some(inner.clone()),
                    _ => None,
                })
                .collect()
        }
    };
}

of_kind!(transcripts, TranscriptFinal, TranscriptFinal);
of_kind!(deltas, AssistantTextDelta, AssistantTextDelta);
of_kind!(dones, AssistantTextDone, AssistantTextDone);
of_kind!(corrections, Correction, Correction);
of_kind!(metrics, TurnMetrics, TurnMetrics);
of_kind!(errors, ErrorEvent, ErrorEvent);
of_kind!(audio_started, AssistantAudioStarted, AssistantAudioStarted);
of_kind!(audio_done, AssistantAudioDone, AssistantAudioDone);

/// The codes of `errors`, in order.
pub fn codes(errors: &[ErrorEvent]) -> Vec<ErrorCode> {
    errors.iter().map(|error| error.code).collect()
}

/// The turn ids of `corrections`, sorted.
pub fn corrected_turns(corrections: &[Correction]) -> Vec<String> {
    let mut turns: Vec<String> = corrections.iter().map(|c| c.turn_id.clone()).collect();
    turns.sort();
    turns
}

// ---------------------------------------------------------------- chat models

/// What a [`ScriptedChat`] does; tests change it as they go, as Python's tests set attributes.
#[derive(Clone)]
struct ChatScript {
    reply: Vec<String>,
    correction: String,
    /// Raised before the first chunk of a reply.
    reply_error: Option<ProviderError>,
    /// Raised by a reply after this many chunks.
    reply_fails_after: Option<(usize, ProviderError)>,
    correction_error: Option<ProviderError>,
    /// When set, the reply waits on it after its first chunk, and a correction before
    /// answering (to test interruptions).
    hold: Option<Signal>,
    /// When set, corrections (only) wait on it before answering; a wait given up is counted.
    correction_hold: Option<Signal>,
    /// When the reply's chunks come out, on the [`VirtualClock`] (one per chunk, from the first).
    reply_at: Vec<Duration>,
    /// When a correction answers.
    correction_at: Option<Duration>,
    clock: Option<VirtualClock>,
}

/// One stream asked of a model: the messages, and the token limit.
pub type ChatCall = (Vec<ChatMessage>, Option<u32>);

struct ChatInner {
    script: Mutex<ChatScript>,
    calls: Mutex<Vec<ChatCall>>,
    corrections_cancelled: Counter,
    replies_open: AtomicUsize,
    most_replies_open: AtomicUsize,
}

/// Python's `ScriptedChat`: replies with its chunks (`"Nice"`, `"! What did you do?"`) and
/// answers correction prompts with its correction ([`CORRECTION`]). A call counts as asked
/// ([`ScriptedChat::seen`]) when its stream is first polled, as a request goes out.
#[derive(Clone)]
pub struct ScriptedChat(Arc<ChatInner>);

impl Default for ScriptedChat {
    fn default() -> Self {
        Self::new()
    }
}

/// Counts a reply stream as open until it ends or is dropped.
struct OpenReply(Arc<ChatInner>);

impl OpenReply {
    fn new(inner: &Arc<ChatInner>) -> Self {
        let open = inner.replies_open.fetch_add(1, Ordering::SeqCst) + 1;
        inner.most_replies_open.fetch_max(open, Ordering::SeqCst);
        Self(Arc::clone(inner))
    }
}

impl Drop for OpenReply {
    fn drop(&mut self) {
        self.0.replies_open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ScriptedChat {
    pub fn new() -> Self {
        Self::replying(&REPLY_CHUNKS, CORRECTION)
    }

    /// A model that replies `chunks` and corrects with `correction`.
    pub fn replying(chunks: &[&str], correction: &str) -> Self {
        Self(Arc::new(ChatInner {
            script: Mutex::new(ChatScript {
                reply: chunks.iter().map(|chunk| (*chunk).to_owned()).collect(),
                correction: correction.to_owned(),
                reply_error: None,
                reply_fails_after: None,
                correction_error: None,
                hold: None,
                correction_hold: None,
                reply_at: Vec::new(),
                correction_at: None,
                clock: None,
            }),
            calls: Mutex::new(Vec::new()),
            corrections_cancelled: Counter::default(),
            replies_open: AtomicUsize::new(0),
            most_replies_open: AtomicUsize::new(0),
        }))
    }

    /// A model that fails every call with `error` (Python's
    /// `ScriptedChat(reply_error=..., correction_error=...)`).
    pub fn failing(error: &ProviderError) -> Self {
        let chat = Self::new();
        chat.set_reply_error(Some(error.clone()));
        chat.set_correction_error(Some(error.clone()));
        chat
    }

    fn script(&self) -> MutexGuard<'_, ChatScript> {
        lock(&self.0.script)
    }

    pub fn set_reply(&self, chunks: &[&str]) {
        self.script().reply = chunks.iter().map(|chunk| (*chunk).to_owned()).collect();
    }

    pub fn set_correction(&self, correction: &str) {
        correction.clone_into(&mut self.script().correction);
    }

    pub fn set_reply_error(&self, error: Option<ProviderError>) {
        self.script().reply_error = error;
    }

    /// The reply fails with `error` once `chunks` chunks are out.
    pub fn fail_reply_after(&self, chunks: usize, error: ProviderError) {
        self.script().reply_fails_after = Some((chunks, error));
    }

    pub fn set_correction_error(&self, error: Option<ProviderError>) {
        self.script().correction_error = error;
    }

    /// From now on, replies wait after their first chunk, and corrections before answering,
    /// until the returned signal is set (Python's `chat.hold = asyncio.Event()`).
    pub fn hold(&self) -> Signal {
        let hold = Signal::new();
        self.script().hold = Some(hold.clone());
        hold
    }

    /// From now on, corrections wait until the returned signal is set (Python's
    /// `chat.correction_hold = asyncio.Event()`).
    pub fn hold_corrections(&self) -> Signal {
        let hold = Signal::new();
        self.script().correction_hold = Some(hold.clone());
        hold
    }

    /// Each reply's chunks come out at these times on `clock` (from the first chunk), and each
    /// correction answers at `correction_at`: the session's latencies are then known exactly.
    pub fn time(
        &self,
        clock: VirtualClock,
        reply_at: &[Duration],
        correction_at: Option<Duration>,
    ) {
        let mut script = self.script();
        script.clock = Some(clock);
        script.reply_at = reply_at.to_vec();
        script.correction_at = correction_at;
    }

    /// Every stream asked, in order.
    pub fn calls(&self) -> Vec<ChatCall> {
        lock(&self.0.calls).clone()
    }

    /// The messages of every stream asked, in order (Python's `seen`).
    pub fn seen(&self) -> Vec<Vec<ChatMessage>> {
        self.calls()
            .into_iter()
            .map(|(messages, _)| messages)
            .collect()
    }

    /// The reply prompts asked, in order.
    pub fn replies_seen(&self) -> Vec<Vec<ChatMessage>> {
        self.seen()
            .into_iter()
            .filter(|messages| !is_correction_prompt(messages))
            .collect()
    }

    /// The correction prompts asked, in order.
    pub fn corrections_seen(&self) -> Vec<Vec<ChatMessage>> {
        self.seen()
            .into_iter()
            .filter(|messages| is_correction_prompt(messages))
            .collect()
    }

    /// `[_is_correction_prompt(m) for m in seen]`.
    pub fn kinds_seen(&self) -> Vec<bool> {
        self.seen()
            .iter()
            .map(|m| is_correction_prompt(m))
            .collect()
    }

    /// Corrections given up while waiting on the correction hold.
    pub fn corrections_cancelled(&self) -> usize {
        self.0.corrections_cancelled.get()
    }

    /// The most reply streams open at once so far.
    pub fn most_replies_open(&self) -> usize {
        self.0.most_replies_open.load(Ordering::SeqCst)
    }

    /// Reply streams open now (started, neither ended nor dropped).
    pub fn replies_open(&self) -> usize {
        self.0.replies_open.load(Ordering::SeqCst)
    }

    fn reply_stream(inner: Arc<ChatInner>) -> BoxStream<'static, Result<String, ProviderError>> {
        let open = OpenReply::new(&inner);
        stream::unfold(
            (inner, 0_usize, Some(open)),
            |(inner, index, open)| async move {
                let open = open?;
                let script = lock(&inner.script).clone();
                if index == 0
                    && let Some(error) = script.reply_error
                {
                    return Some((Err(error), (inner, index + 1, None)));
                }
                if let Some((after, error)) = script.reply_fails_after
                    && index == after
                {
                    return Some((Err(error), (inner, index + 1, None)));
                }
                let chunk = script.reply.get(index)?.clone();
                if index == 1
                    && let Some(hold) = script.hold
                {
                    hold.wait().await;
                }
                if let (Some(clock), Some(at)) = (script.clock, script.reply_at.get(index)) {
                    clock.advance_to(*at).await;
                }
                Some((Ok(chunk), (inner, index + 1, Some(open))))
            },
        )
        .boxed()
    }

    async fn correction(inner: Arc<ChatInner>) -> Result<String, ProviderError> {
        let script = lock(&inner.script).clone();
        if let Some(hold) = script.hold {
            hold.wait().await;
        }
        let script = lock(&inner.script).clone();
        if let Some(hold) = script.correction_hold {
            let cancelled = CountIfCancelled::new(&inner.corrections_cancelled);
            hold.wait().await;
            cancelled.disarm();
        }
        let script = lock(&inner.script).clone();
        if let (Some(clock), Some(at)) = (script.clock, script.correction_at) {
            clock.advance_to(at).await;
        }
        match script.correction_error {
            Some(error) => Err(error),
            None => Ok(script.correction),
        }
    }
}

#[async_trait]
impl ChatModel for ScriptedChat {
    fn stream(
        &self,
        messages: Vec<ChatMessage>,
        max_tokens: Option<u32>,
    ) -> BoxStream<'static, Result<String, ProviderError>> {
        let inner = Arc::clone(&self.0);
        stream::once(async move {
            let correction = is_correction_prompt(&messages);
            lock(&inner.calls).push((messages, max_tokens));
            if correction {
                stream::once(Self::correction(inner)).boxed()
            } else {
                Self::reply_stream(inner)
            }
        })
        .flatten()
        .boxed()
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(Vec::new())
    }
}

/// The scripted model behind each model name (Python's `models` fixture) and the factory that
/// hands it out: the same model for every config that names it, so a test can tell which model
/// served which call. Every config built is kept (Python's `built`).
pub struct Models {
    by_name: Mutex<HashMap<String, ScriptedChat>>,
    built: Mutex<Vec<ProviderConfig>>,
}

impl Models {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            by_name: Mutex::new(HashMap::new()),
            built: Mutex::new(Vec::new()),
        })
    }

    pub fn add(&self, name: &str, chat: &ScriptedChat) {
        lock(&self.by_name).insert(name.to_owned(), chat.clone());
    }

    /// Every config a chat model was built from, in order.
    pub fn built(&self) -> Vec<ProviderConfig> {
        lock(&self.built).clone()
    }
}

impl ChatModelFactory for Models {
    fn create(&self, provider: &ProviderConfig) -> Arc<dyn ChatModel> {
        lock(&self.built).push(provider.clone());
        let chat = lock(&self.by_name)
            .get(&provider.model)
            .cloned()
            .unwrap_or_else(|| panic!("no scripted model named {:?}", provider.model));
        Arc::new(chat)
    }
}

// ---------------------------------------------------------------- the notebook

/// The learning folder as the session sees it (Python's `FakeNotebook`): each call is logged,
/// in order, as `memory`, `opened:<provider id>`, `save` and `closed:<provider id>`.
#[derive(Default)]
pub struct FakeNotebook {
    remembered: Mutex<String>,
    memory_hold: Mutex<Option<Signal>>,
    memory_cancelled: Counter,
    save_hold: Mutex<Option<Signal>>,
    calls: Mutex<Vec<String>>,
    saved: Mutex<Vec<SessionRecord>>,
    /// Notes whose write went all the way through.
    pub written: Counter,
}

impl FakeNotebook {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// What `memory()` answers.
    pub fn remember(&self, memory: &str) {
        memory.clone_into(&mut lock(&self.remembered));
    }

    /// Reading the memory waits until the returned signal is set (a drive that hangs).
    pub fn hold_memory(&self) -> Signal {
        let hold = Signal::new();
        *lock(&self.memory_hold) = Some(hold.clone());
        hold
    }

    /// Memory reads given up while held.
    pub fn memory_cancelled(&self) -> usize {
        self.memory_cancelled.get()
    }

    /// Writing the note waits until the returned signal is set (a slow folder).
    pub fn hold_saves(&self) -> Signal {
        let hold = Signal::new();
        *lock(&self.save_hold) = Some(hold.clone());
        hold
    }

    pub fn calls(&self) -> Vec<String> {
        lock(&self.calls).clone()
    }

    /// How many times `call` was made.
    pub fn count(&self, call: &str) -> usize {
        lock(&self.calls).iter().filter(|c| *c == call).count()
    }

    pub fn opened(&self) -> Vec<String> {
        self.calls()
            .iter()
            .filter_map(|call| call.strip_prefix("opened:").map(str::to_owned))
            .collect()
    }

    pub fn closed(&self) -> Vec<String> {
        self.calls()
            .iter()
            .filter_map(|call| call.strip_prefix("closed:").map(str::to_owned))
            .collect()
    }

    /// Every record saved, as it was when saved.
    pub fn saved(&self) -> Vec<SessionRecord> {
        lock(&self.saved).clone()
    }

    /// The one record saved.
    pub fn record(&self) -> SessionRecord {
        let saved = self.saved();
        assert_eq!(saved.len(), 1, "one note saved, in {:?}", self.calls());
        saved.into_iter().next().expect("one record")
    }

    /// The turns of the one note saved.
    pub fn turns(&self) -> Vec<Turn> {
        self.record().turns().to_vec()
    }
}

#[async_trait]
impl SessionNotebook for FakeNotebook {
    async fn memory(&self) -> String {
        lock(&self.calls).push("memory".to_owned());
        let hold = lock(&self.memory_hold).clone();
        if let Some(hold) = hold {
            let cancelled = CountIfCancelled::new(&self.memory_cancelled);
            hold.wait().await;
            cancelled.disarm();
        }
        lock(&self.remembered).clone()
    }

    async fn save_session(&self, record: SessionRecord) {
        lock(&self.calls).push("save".to_owned());
        lock(&self.saved).push(record);
        let hold = lock(&self.save_hold).clone();
        if let Some(hold) = hold {
            hold.wait().await;
        }
        self.written.bump();
    }

    fn conversation_opened(&self, provider_id: &str) {
        lock(&self.calls).push(format!("opened:{provider_id}"));
    }

    fn conversation_closed(&self, provider_id: &str) {
        lock(&self.calls).push(format!("closed:{provider_id}"));
    }
}

// ---------------------------------------------------------------- speech

/// The models of Python's `DEFAULTS`: Speaches with "whisper", the voice "kokoro".
pub const STT_MODEL: &str = "whisper";
pub const TTS_MODEL: &str = "kokoro";
/// The GPU default (`GPU_MODEL`), and where the models folder has it (`GPU_PATH`).
pub const GPU_MODEL: &str = "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin";
pub const GPU_PATH: &str = "models--ggerganov--whisper.cpp/snapshots/0123/ggml-small.en-q8_0.bin";
/// Curated models that are not installed unless a test says so.
pub const TINY: &str = "Systran/faster-whisper-tiny.en";
pub const KOKORO_INT8: &str = "speaches-ai/Kokoro-82M-v1.0-ONNX-int8";
pub const MEDIUM_Q5: &str = "ggerganov/whisper.cpp/ggml-medium.en-q5_0.bin";

/// The speech settings when nothing is saved (Python's `DEFAULTS`).
pub fn speech_defaults() -> SpeechSettings {
    SpeechSettings {
        stt_model: STT_MODEL.to_owned(),
        stt_engine: SttEngine::Openai,
        stt_gpu_model: GPU_MODEL.to_owned(),
        tts_model: TTS_MODEL.to_owned(),
        tts_voice: "af_heart".to_owned(),
        tts_speed: 0.95,
        max_turn_s: 120,
    }
}

/// The voice of `SPEECH`, the session's speech while nothing is saved.
pub fn default_voice() -> VoiceChoice {
    VoiceChoice {
        model: TTS_MODEL.to_owned(),
        voice: "af_heart".to_owned(),
        speed: 0.95,
        sample_rate_hz: None,
    }
}

/// Where the models folder has `model_id`: a Hugging Face cache path, as `HfModelFiles` gives.
pub fn snapshot_path(model_id: &str) -> String {
    let mut parts = model_id.splitn(3, '/');
    let org = parts.next().unwrap_or_default();
    let name = parts.next().unwrap_or_default();
    let file = parts.next().unwrap_or_default();
    format!("models--{org}--{name}/snapshots/0123/{file}")
}

/// The saved speech settings (Python's `SavedSpeech`); nothing saved means the defaults. Loads
/// can be made to fail, as a closed database does.
#[derive(Default)]
pub struct SavedSpeech {
    saved: Mutex<Option<SpeechSettings>>,
    fail_loads: AtomicBool,
}

impl SavedSpeech {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn put(&self, settings: Option<SpeechSettings>) {
        *lock(&self.saved) = settings;
    }

    /// The defaults with `change` made, saved (Python's `DEFAULTS.model_copy(update=...)`).
    pub fn save_with(&self, change: impl FnOnce(&mut SpeechSettings)) {
        let mut settings = speech_defaults();
        change(&mut settings);
        self.put(Some(settings));
    }

    pub fn fail_loads(&self, fail: bool) {
        self.fail_loads.store(fail, Ordering::SeqCst);
    }
}

#[async_trait]
impl SpeechSettingsRepository for SavedSpeech {
    async fn load(&self) -> Result<Option<SpeechSettings>, StorageError> {
        if self.fail_loads.load(Ordering::SeqCst) {
            return Err(StorageError::Closed);
        }
        Ok(lock(&self.saved).clone())
    }

    async fn save(&self, settings: &SpeechSettings) -> Result<(), StorageError> {
        *lock(&self.saved) = Some(settings.clone());
        Ok(())
    }
}

/// Speaches, holding the models of one kind: by default the two defaults, as `just voice`
/// preloads them.
pub struct FakeSpeaches {
    installed: Mutex<BTreeSet<String>>,
}

impl FakeSpeaches {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            installed: Mutex::new([STT_MODEL, TTS_MODEL].map(str::to_owned).into()),
        })
    }

    pub fn install(&self, model_id: &str) {
        lock(&self.installed).insert(model_id.to_owned());
    }
}

#[async_trait]
impl SpeechModelServer for FakeSpeaches {
    async fn is_speaches(&self) -> bool {
        true
    }

    async fn installed(&self) -> Result<BTreeSet<String>, SpeechError> {
        Ok(lock(&self.installed).clone())
    }

    async fn voices(&self, _model_id: &str) -> Result<Vec<Voice>, SpeechError> {
        Ok(Vec::new())
    }

    async fn unload(&self, _model_id: &str) -> Result<(), SpeechError> {
        Ok(())
    }
}

/// The models folder the GPU engine reads (`VT_SPEECH_MODELS_DIR`): empty until a test puts a
/// model there. A conversation never downloads or removes anything.
#[derive(Default)]
pub struct ModelsFolder {
    models: Mutex<BTreeSet<String>>,
}

impl ModelsFolder {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn add(&self, model_id: &str) {
        lock(&self.models).insert(model_id.to_owned());
    }

    pub fn remove(&self, model_id: &str) {
        lock(&self.models).remove(model_id);
    }
}

#[async_trait]
impl ModelFiles for ModelsFolder {
    fn progress(&self) -> Option<(String, DownloadProgress)> {
        None
    }

    async fn download(&self, model_id: &str) -> Result<(), DownloadFailure> {
        panic!("a conversation downloaded {model_id}");
    }

    async fn cancel(&self) {}

    async fn delete(&self, model_id: &str) -> Result<(), SpeechSettingsError> {
        panic!("a conversation deleted {model_id}");
    }

    async fn incomplete(&self) -> BTreeSet<String> {
        BTreeSet::new()
    }

    async fn present(&self, model_ids: &[String]) -> BTreeSet<String> {
        let models = lock(&self.models);
        model_ids
            .iter()
            .filter(|id| models.contains(*id))
            .cloned()
            .collect()
    }

    async fn snapshot_path(&self, model_id: &str) -> Option<String> {
        lock(&self.models)
            .contains(model_id)
            .then(|| snapshot_path(model_id))
    }

    async fn snapshot_dir(&self, _model_id: &str) -> Option<String> {
        None
    }

    fn cleanup(&self) {}
}

/// One transcription asked: the WAV, the model and the timeout.
#[derive(Debug, Clone, PartialEq)]
pub struct Heard {
    pub wav: Vec<u8>,
    pub model: String,
    pub timeout: Duration,
}

fn status(model: &str) -> ModelStatus {
    ModelStatus {
        base_url: "http://localhost:8000/v1".to_owned(),
        model: model.to_owned(),
        reachable: true,
        model_ready: true,
        detail: None,
    }
}

/// Speech recognition on Speaches (Python's `FakeStt`): it hears "I have went to the beach".
pub struct FakeStt {
    text: Mutex<String>,
    error: Mutex<Option<SpeechError>>,
    hold: Mutex<Option<Signal>>,
    takes: Mutex<Option<(VirtualClock, Duration)>>,
    heard: Mutex<Vec<Heard>>,
    /// Transcriptions that came back (with text, nothing or the error) instead of being
    /// cancelled.
    pub answered: Counter,
}

impl FakeStt {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            text: Mutex::new("I have went to the beach".to_owned()),
            error: Mutex::new(None),
            hold: Mutex::new(None),
            takes: Mutex::new(None),
            heard: Mutex::new(Vec::new()),
            answered: Counter::default(),
        })
    }

    pub fn set_text(&self, text: &str) {
        text.clone_into(&mut lock(&self.text));
    }

    pub fn set_error(&self, error: Option<SpeechError>) {
        *lock(&self.error) = error;
    }

    /// Transcriptions wait until the returned signal is set.
    pub fn hold(&self) -> Signal {
        let hold = Signal::new();
        *lock(&self.hold) = Some(hold.clone());
        hold
    }

    /// Each transcription takes `took` on `clock` (it moves the paused clock that far).
    pub fn takes(&self, clock: VirtualClock, took: Duration) {
        *lock(&self.takes) = Some((clock, took));
    }

    /// Each transcription asked, in order.
    pub fn heard(&self) -> Vec<Heard> {
        lock(&self.heard).clone()
    }
}

#[async_trait]
impl SpeechToText for FakeStt {
    async fn transcribe(
        &self,
        wav: Vec<u8>,
        model: &str,
        timeout: Duration,
    ) -> Result<String, SpeechError> {
        lock(&self.heard).push(Heard {
            wav,
            model: model.to_owned(),
            timeout,
        });
        let hold = lock(&self.hold).clone();
        if let Some(hold) = hold {
            hold.wait().await;
        }
        let takes = *lock(&self.takes);
        if let Some((clock, took)) = takes {
            clock.advance_to(clock.elapsed() + took).await;
        }
        self.answered.bump();
        if let Some(error) = lock(&self.error).clone() {
            return Err(error);
        }
        Ok(lock(&self.text).clone())
    }

    async fn status(&self, model: &str) -> ModelStatus {
        status(model)
    }
}

/// The whisper.cpp server (Python's `FakeGpu`), as a conversation on it sees it: running, and
/// it hears "I have gone to the beach".
pub struct FakeGpu {
    up: AtomicBool,
    load_error: Mutex<Option<SpeechError>>,
    loaded: Mutex<Vec<String>>,
    text: Mutex<String>,
    error: Mutex<Option<SpeechError>>,
    hold: Mutex<Option<Signal>>,
    asked: Mutex<Vec<String>>,
}

impl FakeGpu {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            up: AtomicBool::new(true),
            load_error: Mutex::new(None),
            loaded: Mutex::new(Vec::new()),
            text: Mutex::new("I have gone to the beach".to_owned()),
            error: Mutex::new(None),
            hold: Mutex::new(None),
            asked: Mutex::new(Vec::new()),
        })
    }

    pub fn set_up(&self, up: bool) {
        self.up.store(up, Ordering::SeqCst);
    }

    pub fn set_load_error(&self, error: Option<SpeechError>) {
        *lock(&self.load_error) = error;
    }

    pub fn set_text(&self, text: &str) {
        text.clone_into(&mut lock(&self.text));
    }

    pub fn set_error(&self, error: Option<SpeechError>) {
        *lock(&self.error) = error;
    }

    /// Transcriptions wait until the returned signal is set.
    pub fn hold(&self) -> Signal {
        let hold = Signal::new();
        *lock(&self.hold) = Some(hold.clone());
        hold
    }

    /// The model paths `load` was asked for.
    pub fn loaded(&self) -> Vec<String> {
        lock(&self.loaded).clone()
    }

    /// The model path of each transcription.
    pub fn asked(&self) -> Vec<String> {
        lock(&self.asked).clone()
    }
}

#[async_trait]
impl SpeechToText for FakeGpu {
    async fn transcribe(
        &self,
        _wav: Vec<u8>,
        model: &str,
        _timeout: Duration,
    ) -> Result<String, SpeechError> {
        lock(&self.asked).push(model.to_owned());
        let hold = lock(&self.hold).clone();
        if let Some(hold) = hold {
            hold.wait().await;
        }
        if let Some(error) = lock(&self.error).clone() {
            return Err(error);
        }
        Ok(lock(&self.text).clone())
    }

    async fn status(&self, model: &str) -> ModelStatus {
        status(model)
    }
}

#[async_trait]
impl GpuSpeechToText for FakeGpu {
    async fn running(&self) -> bool {
        self.up.load(Ordering::SeqCst)
    }

    async fn load(&self, model: &str) -> Result<(), SpeechError> {
        lock(&self.loaded).push(model.to_owned());
        lock(&self.load_error).clone().map_or(Ok(()), Err)
    }
}

#[derive(Clone, Default)]
struct TtsScript {
    error: Option<SpeechError>,
    fail_after: usize,
    hold: Option<Signal>,
    /// Each word takes this long on the clock before it comes out.
    takes: Option<(VirtualClock, Duration)>,
}

/// The voice (Python's `FakeTts`): says each word of a sentence as one chunk of "audio" (the
/// word's bytes).
#[derive(Default)]
pub struct FakeTts {
    /// Read as each word comes out, as Python read the fake's attributes.
    script: Arc<Mutex<TtsScript>>,
    said: Mutex<Vec<(String, VoiceChoice)>>,
}

impl FakeTts {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The voice fails with `error` once `fail_after` words are out.
    pub fn fail(&self, error: Option<SpeechError>, fail_after: usize) {
        let mut script = lock(&self.script);
        script.error = error;
        script.fail_after = fail_after;
    }

    /// Each sentence waits after its first word until the returned signal is set.
    pub fn hold(&self) -> Signal {
        let hold = Signal::new();
        lock(&self.script).hold = Some(hold.clone());
        hold
    }

    /// Each word takes `took` on `clock` (it moves the paused clock that far) before it comes
    /// out.
    pub fn takes(&self, clock: VirtualClock, took: Duration) {
        lock(&self.script).takes = Some((clock, took));
    }

    /// The sentences spoken, in order.
    pub fn said(&self) -> Vec<String> {
        lock(&self.said)
            .iter()
            .map(|(text, _)| text.clone())
            .collect()
    }

    /// The voice of each sentence spoken.
    pub fn voices(&self) -> Vec<VoiceChoice> {
        lock(&self.said)
            .iter()
            .map(|(_, voice)| voice.clone())
            .collect()
    }
}

#[async_trait]
impl TextToSpeech for FakeTts {
    fn synthesize(
        &self,
        text: &str,
        voice: &VoiceChoice,
    ) -> BoxStream<'static, Result<Bytes, SpeechError>> {
        lock(&self.said).push((text.to_owned(), voice.clone()));
        let script = Arc::clone(&self.script);
        let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
        stream::unfold((0_usize, false), move |(index, ended)| {
            let script = lock(&script).clone();
            let word = words.get(index).cloned();
            async move {
                if ended {
                    return None;
                }
                let word = word?;
                if let Some(error) = script.error
                    && index == script.fail_after
                {
                    return Some((Err(error), (index + 1, true)));
                }
                if index == 1
                    && let Some(hold) = script.hold
                {
                    hold.wait().await;
                }
                if let Some((clock, took)) = script.takes {
                    clock.advance_to(clock.elapsed() + took).await;
                }
                Some((Ok(Bytes::from(word.into_bytes())), (index + 1, false)))
            }
        })
        .boxed()
    }

    async fn status(&self, model: &str) -> ModelStatus {
        status(model)
    }
}

// ---------------------------------------------------------------- logs

/// Captures every event logged on this thread, `TRACE` included, until the guard is dropped:
/// the session's tasks run on the test's thread (a current-thread runtime), so their logs are
/// caught too.
pub fn capture_logs() -> (Logs, tracing::dispatcher::DefaultGuard) {
    let logs = Logs::default();
    let dispatch = capture_into(&logs, async {
        tracing::dispatcher::get_default(tracing::Dispatch::clone)
    })
    .now_or_never()
    .expect("a future that is ready at once");
    let guard = tracing::dispatcher::set_default(&dispatch);
    (logs, guard)
}

/// Where the session logs.
pub const SESSION_TARGET: &str = "vt_api::realtime::session";

/// The speech service's fakes, before they join a [`Fixture`].
pub struct SpeechFakes {
    pub saved: Arc<SavedSpeech>,
    pub recognition_server: Arc<FakeSpeaches>,
    pub voice_server: Arc<FakeSpeaches>,
    pub folder: Arc<ModelsFolder>,
    pub stt: Arc<FakeStt>,
    pub gpu: Arc<FakeGpu>,
    pub tts: Arc<FakeTts>,
}

impl SpeechFakes {
    pub fn new() -> Self {
        Self {
            saved: SavedSpeech::new(),
            recognition_server: FakeSpeaches::new(),
            voice_server: FakeSpeaches::new(),
            folder: ModelsFolder::new(),
            stt: FakeStt::new(),
            gpu: FakeGpu::new(),
            tts: FakeTts::new(),
        }
    }

    /// The service's arguments in services mode: Speaches, the models folder (which makes the
    /// GPU engine usable, though it holds nothing until a test puts a model there) and
    /// whisper.cpp, measured on `clock`.
    pub fn deps(&self, clock: VirtualClock) -> SpeechDeps {
        SpeechDeps {
            repository: self.saved.clone(),
            stt: self.stt.clone(),
            tts: self.tts.clone(),
            recognition_server: self.recognition_server.clone(),
            voice_server: self.voice_server.clone(),
            files: Some(self.folder.clone()),
            defaults: speech_defaults(),
            gpu_stt: Some(self.gpu.clone()),
            clock: clock.clock(),
            mode: SpeechMode::Services,
            models_changed: None,
        }
    }
}

impl Default for SpeechFakes {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- the fixture

/// Python's fixtures, wired as `test_session.py` wires them: the real LLM, learner and speech
/// services over fakes, a [`FakeNotebook`], and a [`Socket`].
pub struct Fixture {
    pub clock: VirtualClock,
    /// The environment's model: both tasks use it while nothing is saved.
    pub chat: ScriptedChat,
    pub models: Arc<Models>,
    pub saved_llm: Arc<MemoryRepository>,
    pub llm: Arc<LlmService>,
    pub learner_profile: Arc<MemoryLearnerRepository>,
    pub learner: Arc<LearnerService>,
    pub saved_speech: Arc<SavedSpeech>,
    pub recognition_server: Arc<FakeSpeaches>,
    pub voice_server: Arc<FakeSpeaches>,
    pub folder: Arc<ModelsFolder>,
    pub stt: Arc<FakeStt>,
    pub gpu: Arc<FakeGpu>,
    pub tts: Arc<FakeTts>,
    /// Built from the fakes above; [`Fixture::rebuild_speech`] makes another.
    pub speech: Arc<SpeechService>,
    pub notebook: Arc<FakeNotebook>,
    pub socket: Arc<Socket>,
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}

impl Fixture {
    /// Call on a paused runtime.
    pub fn new() -> Self {
        let clock = VirtualClock::new();
        let chat = ScriptedChat::new();
        let models = Models::new();
        models.add(ENV_MODEL, &chat);
        let saved_llm = MemoryRepository::new();
        let llm = Arc::new(LlmService::new(LlmDeps {
            repository: saved_llm.clone(),
            chat_models: models.clone(),
            environment: environment(),
            new_id: sequential_ids(),
            warm_up: None,
        }));
        let learner_profile = MemoryLearnerRepository::new();
        let learner = Arc::new(LearnerService::new(
            learner_profile.clone(),
            learner_environment(),
            NATIVE_LANGUAGE.to_owned(),
        ));
        let fakes = SpeechFakes::new();
        let speech = SpeechService::new(fakes.deps(clock));
        let SpeechFakes {
            saved,
            recognition_server,
            voice_server,
            folder,
            stt,
            gpu,
            tts,
        } = fakes;
        Self {
            clock,
            chat,
            models,
            saved_llm,
            llm,
            learner_profile,
            learner,
            saved_speech: saved,
            recognition_server,
            voice_server,
            folder,
            stt,
            gpu,
            tts,
            speech,
            notebook: FakeNotebook::new(),
            socket: Socket::new(),
        }
    }

    /// The LLM settings store fails every call, as a closed database does.
    pub fn break_llm_store(&mut self) {
        self.llm = Arc::new(LlmService::new(LlmDeps {
            repository: Arc::new(BrokenStore),
            chat_models: self.models.clone(),
            environment: environment(),
            new_id: sequential_ids(),
            warm_up: None,
        }));
    }

    /// The learner profile's store fails every call.
    pub fn break_learner_store(&mut self) {
        self.learner = Arc::new(LearnerService::new(
            Arc::new(BrokenStore),
            learner_environment(),
            NATIVE_LANGUAGE.to_owned(),
        ));
    }

    /// The speech service's arguments over the fixture's fakes (Python's `speech` fixture).
    pub fn speech_deps(&self) -> SpeechDeps {
        SpeechFakes {
            saved: Arc::clone(&self.saved_speech),
            recognition_server: Arc::clone(&self.recognition_server),
            voice_server: Arc::clone(&self.voice_server),
            folder: Arc::clone(&self.folder),
            stt: Arc::clone(&self.stt),
            gpu: Arc::clone(&self.gpu),
            tts: Arc::clone(&self.tts),
        }
        .deps(self.clock)
    }

    /// A new speech service from [`Fixture::speech_deps`] with `change` made; sessions made
    /// afterwards use it.
    pub fn rebuild_speech(&mut self, change: impl FnOnce(&mut SpeechDeps)) {
        let mut deps = self.speech_deps();
        change(&mut deps);
        self.speech = SpeechService::new(deps);
    }

    /// Saved speech settings whose recognition and voice models are not installed: the
    /// defaults stand in, and the session warns.
    pub fn save_missing_models(&self) {
        self.saved_speech.save_with(|settings| {
            TINY.clone_into(&mut settings.stt_model);
            KOKORO_INT8.clone_into(&mut settings.tts_model);
            "bf_emma".clone_into(&mut settings.tts_voice);
        });
    }

    /// whisper.cpp (GPU) chosen, running, and its default model in the folder: conversations
    /// transcribe on the GPU, with Speaches as the fallback (Python's `_on_the_gpu`).
    pub fn put_on_the_gpu(&self) {
        self.saved_speech
            .save_with(|settings| settings.stt_engine = SttEngine::Whispercpp);
        self.folder.add(GPU_MODEL);
    }

    /// The session's arguments over `socket` and `notebook`.
    pub fn deps(&self, socket: &Arc<Socket>, notebook: Arc<dyn SessionNotebook>) -> SessionDeps {
        SessionDeps {
            send: socket.send(),
            send_audio: socket.send_audio(),
            llm: Arc::clone(&self.llm),
            learner: Arc::clone(&self.learner),
            speech: Arc::clone(&self.speech),
            notebook,
            clock: self.clock.clock(),
            now: Arc::new(started),
        }
    }

    /// Python's `session` fixture: over [`Fixture::socket`] and [`Fixture::notebook`].
    pub fn session(&self) -> Arc<ConversationSession> {
        ConversationSession::new(self.deps(&self.socket, self.notebook.clone()))
    }

    /// Another session on the same services, over its own socket and notebook (Python's
    /// `_another_session`: a reconnect, or another window).
    pub fn another_session(&self) -> (Arc<ConversationSession>, Arc<Socket>, Arc<FakeNotebook>) {
        let socket = Socket::new();
        let notebook = FakeNotebook::new();
        let session = ConversationSession::new(self.deps(&socket, notebook.clone()));
        (session, socket, notebook)
    }

    /// Milestone 2's notebook over a provider gate of its own.
    pub fn gate_only_notebook() -> (Arc<GateOnlyNotebook>, Arc<ProviderGate>) {
        let gate = Arc::new(ProviderGate::new());
        (Arc::new(GateOnlyNotebook::new(Arc::clone(&gate))), gate)
    }

    /// Saves "Conversation on Anthropic at work with sonnet, Corrections on the same provider
    /// with haiku" (Python's `_sonnet_and_haiku`). Each model answers both kinds of prompt in
    /// its own words, so the events show which one served which call.
    pub fn sonnet_and_haiku(&self) -> (ScriptedChat, ScriptedChat) {
        let sonnet = ScriptedChat::replying(&["Sonnet", " replies."], CORRECTION);
        let haiku = ScriptedChat::replying(&["Haiku", " replies."], HAIKU_CORRECTION);
        self.models.add("sonnet", &sonnet);
        self.models.add("haiku", &haiku);
        self.saved_llm.put(Some(saved_llm(
            vec![work()],
            &[
                (LlmTask::Conversation, assignment("work", "sonnet")),
                (LlmTask::Corrections, assignment("work", "haiku")),
            ],
        )));
        (sonnet, haiku)
    }

    /// Saves "Conversation on Anthropic at work with sonnet, Corrections on their own provider,
    /// `OpenAI` with gpt-5-mini, which rejects the key on every call" (Python's
    /// `_failing_corrections`).
    pub fn failing_corrections(&self) -> (ScriptedChat, ScriptedChat) {
        let sonnet = ScriptedChat::replying(&["Sonnet", " replies."], CORRECTION);
        let grader_model = ScriptedChat::failing(&rejected());
        self.models.add("sonnet", &sonnet);
        self.models.add("gpt-5-mini", &grader_model);
        self.saved_llm.put(Some(saved_llm(
            vec![work(), grader()],
            &[
                (LlmTask::Conversation, assignment("work", "sonnet")),
                (LlmTask::Corrections, assignment("grader", "gpt-5-mini")),
            ],
        )));
        (sonnet, grader_model)
    }
}

// ---------------------------------------------------------------- driving a session

/// `session.handle(event)`, which must succeed within [`LIMIT`]: whether the session goes on.
pub async fn handled(session: &ConversationSession, event: ClientEvent) -> bool {
    within("the session's handling of an event", session.handle(event))
        .await
        .expect("the event is handled")
}

/// `session.handle(event)` as it ended, within [`LIMIT`].
pub async fn handle(
    session: &ConversationSession,
    event: ClientEvent,
) -> Result<bool, SessionError> {
    within("the session's handling of an event", session.handle(event)).await
}

/// `session.close()`, within [`LIMIT`].
pub async fn close(session: &ConversationSession) {
    within("the session's close", session.close()).await;
}

/// Half a second of silence at 16 kHz (Python's `HALF_A_SECOND`).
pub const HALF_A_SECOND: usize = 16_000;

/// Sends `pcm` as microphone frames of 640 bytes (Python's `_speak`).
pub fn speak(session: &ConversationSession, pcm: &[u8]) {
    for frame in pcm.chunks(640) {
        session.audio(Bytes::copy_from_slice(frame));
    }
}

/// Half a second of speech, then `input.commit` (Python's `_say`).
pub async fn say(session: &ConversationSession) {
    speak(session, &[0; HALF_A_SECOND]);
    handled(session, commit()).await;
}
