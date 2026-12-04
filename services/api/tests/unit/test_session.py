"""The conversation session with scripted chat models and fake speech: no network,
deterministic timing."""

import asyncio
import copy
import itertools
import json
import logging
from collections.abc import AsyncIterator, Callable, Sequence
from contextlib import suppress
from dataclasses import dataclass, field, replace
from datetime import UTC, datetime
from typing import cast, get_args
from unittest.mock import AsyncMock, create_autospec

import pytest
from pydantic import SecretStr
from starlette.websockets import WebSocketDisconnect

from vt_api.adapters.model_files import HfModelFiles
from vt_api.adapters.provider_errors import connection_failed, from_status, timed_out
from vt_api.adapters.speaches import SpeachesServer
from vt_api.domain.audio import duration_s
from vt_api.domain.llm import (
    ChatMessage,
    ProviderConfig,
    ProviderError,
    ProviderErrorReason,
    RegisteredProvider,
    SavedLlmSettings,
    TaskAssignment,
    environment_config,
)
from vt_api.domain.notebook.session import NoteCorrection, SessionRecord, Turn
from vt_api.domain.speech import (
    EngineUnreachable,
    GpuProblem,
    Recognition,
    SessionSpeech,
    VoiceChoice,
    transcription_timeout_s,
)
from vt_api.ports.llm import ChatModel
from vt_api.realtime import session as realtime_session
from vt_api.realtime.session import ConversationSession
from vt_api.services.learner import LearnerService
from vt_api.services.llm import LlmService
from vt_api.services.notebook import NotebookService
from vt_api.services.speech import SpeechService
from vt_contracts.learner import LearnerProfile
from vt_contracts.llm import ENVIRONMENT_PROVIDER_ID, LlmTask, ProviderCreate, TaskInput
from vt_contracts.speech import ModelStatus, SpeechSettings
from vt_contracts.ws import (
    AssistantAudioDone,
    AssistantAudioStarted,
    AssistantTextDelta,
    AssistantTextDone,
    Correction,
    CorrectionItem,
    ErrorEvent,
    InputCommit,
    InputInterrupt,
    InputText,
    ServerEvent,
    SessionEnd,
    SessionReady,
    SessionStart,
    SessionUpdate,
    TranscriptFinal,
    TurnMetrics,
)

CORRECTION = json.dumps(
    {
        "corrected": "I went to the beach",
        "items": [
            {
                "original": "have went",
                "suggestion": "went",
                "kind": "grammar",
                "explanation": "Pasado simple.",
            }
        ],
    }
)
ITEM = CorrectionItem(
    original="have went", suggestion="went", kind="grammar", explanation="Pasado simple."
)
"""`CORRECTION`'s one item, as the session parses it."""


@dataclass
class ScriptedChat:
    """Replies with `reply`; answers correction prompts with `correction`."""

    reply: Sequence[str] = ("Nice", "! What did you do?")
    correction: str = CORRECTION
    reply_error: ProviderError | None = None
    correction_error: ProviderError | None = None
    hold: asyncio.Event | None = None
    """When set, the reply waits on it after its first chunk (to test interruptions)."""
    correction_hold: asyncio.Event | None = None
    """When set, corrections (only) wait on it before answering."""
    corrections_cancelled: int = 0
    """Corrections cancelled while waiting on `correction_hold`."""
    seen: list[list[ChatMessage]] = field(default_factory=list)

    async def stream(
        self, messages: Sequence[ChatMessage], *, max_tokens: int | None = None
    ) -> AsyncIterator[str]:
        self.seen.append(list(messages))
        if "corrections as JSON" in messages[0].content:
            if self.hold:
                await self.hold.wait()
            if self.correction_hold:
                try:
                    await self.correction_hold.wait()
                except asyncio.CancelledError:
                    self.corrections_cancelled += 1
                    raise
            if self.correction_error:
                raise self.correction_error
            yield self.correction
            return
        if self.reply_error:
            raise self.reply_error
        for index, chunk in enumerate(self.reply):
            if index == 1 and self.hold:
                await self.hold.wait()
            yield chunk

    async def list_models(self) -> list[str]:
        return []


SPEECH = SessionSpeech(
    recognition=Recognition("openai", "whisper", "whisper"),
    voice=VoiceChoice("kokoro", "af_heart", 0.95),
    max_turn_s=120,
)
GPU_MODEL = "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin"
GPU_PATH = f"models--ggerganov--whisper.cpp/snapshots/0123/{GPU_MODEL.rsplit('/', 1)[1]}"
ON_THE_GPU = replace(
    SPEECH,
    recognition=Recognition("whispercpp", GPU_MODEL, GPU_PATH),
    fallback=SPEECH.recognition,
)
GPU_UNAVAILABLE = (
    "whisper.cpp (GPU) is not running: Speaches transcribes this conversation. Start it with "
    "`just voice gpu`, or choose Speaches in Settings → Voice."
)
GPU_STOPPED = (
    "whisper.cpp (GPU) stopped answering: Speaches transcribes the rest of this conversation."
)
DEFAULTS = SpeechSettings(
    stt_model="whisper",
    stt_engine="openai",
    stt_gpu_model="ggerganov/whisper.cpp/ggml-small.en-q8_0.bin",
    tts_model="kokoro",
    tts_voice="af_heart",
    tts_speed=0.95,
    max_turn_s=120,
)


class SavedSpeech:
    """The saved speech settings; nothing saved means the defaults."""

    def __init__(self, saved: SpeechSettings | None = None) -> None:
        self.saved = saved

    async def load(self) -> SpeechSettings | None:
        return self.saved

    async def save(self, settings: SpeechSettings) -> None:
        self.saved = settings


@dataclass
class FakeStt:
    text: str = "I have went to the beach"
    error: ProviderError | None = None
    hold: asyncio.Event | None = None
    heard: list[bytes] = field(default_factory=list)
    asked: list[tuple[str, float]] = field(default_factory=list)
    """The model and timeout of each transcription."""
    answered: int = 0
    """Transcriptions that came back (with text, nothing or `error`) instead of being
    cancelled."""

    async def transcribe(self, wav: bytes, model: str, timeout_s: float) -> str:
        self.heard.append(wav)
        self.asked.append((model, timeout_s))
        if self.hold:
            await self.hold.wait()
        self.answered += 1
        if self.error:
            raise self.error
        return self.text

    async def status(self, model: str) -> ModelStatus:
        raise NotImplementedError


@dataclass
class FakeGpu:
    """The whisper.cpp server, as a conversation on it sees it: loaded when it started."""

    text: str = "I have gone to the beach"
    error: ProviderError | None = None
    hold: asyncio.Event | None = None
    asked: list[str] = field(default_factory=list)
    """The model path of each transcription."""

    async def running(self) -> bool:
        raise NotImplementedError

    async def load(self, model: str) -> None:
        raise NotImplementedError

    async def transcribe(self, wav: bytes, model: str, timeout_s: float) -> str:
        self.asked.append(model)
        if self.hold:
            await self.hold.wait()
        if self.error:
            raise self.error
        return self.text

    async def status(self, model: str) -> ModelStatus:
        raise NotImplementedError


@dataclass
class FakeTts:
    """Says each word of a sentence as one chunk of "audio" (the word's bytes)."""

    error: ProviderError | None = None
    fail_after: int = 0
    """Words spoken before `error`."""
    hold: asyncio.Event | None = None
    """When set, waits on it after the first word."""
    said: list[str] = field(default_factory=list)
    voices: list[VoiceChoice] = field(default_factory=list)

    async def synthesize(self, text: str, voice: VoiceChoice) -> AsyncIterator[bytes]:
        self.said.append(text)
        self.voices.append(voice)
        for index, word in enumerate(text.split()):
            if self.error and index == self.fail_after:
                raise self.error
            if index == 1 and self.hold:
                await self.hold.wait()
            yield word.encode()

    async def status(self, model: str) -> ModelStatus:
        raise NotImplementedError


ENV_MODEL = "gpt-oss:120b"
"""`VT_LLM_MODEL`: the conversation's model while nothing is saved."""

# Test keys are built at runtime: secret scanners flag key-like literals.
ENV_KEY = "fake" * 3 + "env0"
WORK_KEY = "fake" * 3 + "work"
CORRECTIONS_KEY = "fake" * 3 + "corr"

WORK = RegisteredProvider(
    "work", "Anthropic at work", "anthropic", "https://api.anthropic.com", SecretStr(WORK_KEY)
)
"""A registered provider whose key serves two models: "sonnet" and "haiku"."""

CORRECTIONS_FAILED = ErrorEvent(
    code="corrections_failed",
    message=(
        "Corrections are unavailable: The provider rejected the API key. Check the Corrections "
        "task in Settings → Language model."
    ),
    retryable=True,
)


def _rejected() -> ProviderError:
    return ProviderError("auth", "The provider rejected the API key.")


class SavedLlm:
    """The saved LLM settings; nothing saved means the environment's (`VT_LLM_*`)."""

    def __init__(self, saved: SavedLlmSettings | None = None) -> None:
        self.saved = saved

    async def load(self) -> SavedLlmSettings | None:
        return self.saved

    async def save(self, settings: SavedLlmSettings) -> None:
        self.saved = settings

    async def clear(self) -> None:
        self.saved = None


@pytest.fixture
def chat() -> ScriptedChat:
    """The environment's model: both tasks use it while nothing is saved."""
    return ScriptedChat()


@pytest.fixture
def models(chat: ScriptedChat) -> dict[str, ScriptedChat]:
    """The scripted model behind each model name. The factory hands out the same one for every
    config that names it, so a test can tell which model served which call; tests that save
    other tasks add their models here."""
    return {ENV_MODEL: chat}


@pytest.fixture
def built() -> list[ProviderConfig]:
    """Every config the factory built a chat model from."""
    return []


@pytest.fixture
def saved_llm() -> SavedLlm:
    return SavedLlm()


@pytest.fixture
def llm(
    saved_llm: SavedLlm, models: dict[str, ScriptedChat], built: list[ProviderConfig]
) -> LlmService:
    """The real service over fake storage and a fake factory; the environment is Ollama Cloud.
    Settings saved in `saved_llm` before `session.start` apply to that session."""

    def factory(provider: ProviderConfig) -> ChatModel:
        built.append(provider)
        return models[provider.model]

    environment = environment_config(
        kind="ollama_cloud",
        base_url="https://ollama.com",
        model=ENV_MODEL,
        api_key=SecretStr(ENV_KEY),
    )
    return LlmService(repository=saved_llm, chat_models=factory, environment=environment)


@pytest.fixture
def events() -> list[ServerEvent]:
    return []


@pytest.fixture
def audio() -> list[bytes]:
    return []


@pytest.fixture
def stt() -> FakeStt:
    return FakeStt()


@pytest.fixture
def tts() -> FakeTts:
    return FakeTts()


@pytest.fixture
def gpu() -> FakeGpu:
    return FakeGpu()


@pytest.fixture
def saved_speech() -> SavedSpeech:
    return SavedSpeech()


@pytest.fixture
def speech(saved_speech: SavedSpeech, stt: FakeStt, tts: FakeTts, gpu: FakeGpu) -> SpeechService:
    """The models folder makes the GPU engine usable, but holds nothing: tests put a
    conversation on the GPU through `for_session`."""
    return SpeechService(
        repository=saved_speech,
        stt=stt,
        tts=tts,
        recognition_server=create_autospec(SpeachesServer, instance=True),
        voice_server=create_autospec(SpeachesServer, instance=True),
        files=create_autospec(HfModelFiles, instance=True),
        defaults=DEFAULTS,
        gpu_stt=gpu,
    )


@pytest.fixture
def send_yields() -> bool:
    """Whether sending an event lets other tasks run first, as a real socket can. Tests that
    race two tasks across a send turn it on with `@pytest.mark.parametrize`."""
    return False


STARTED = datetime(2026, 12, 1, 18, 30, tzinfo=UTC)
"""The session's `now()`: when every test conversation starts."""


@dataclass
class FakeNotebook:
    """The learning folder as the session sees it: each call is logged, in order."""

    remembered: str = ""
    """What `memory()` answers."""
    memory_hold: asyncio.Event | None = None
    """When set, reading the memory waits on it (a drive that hangs)."""
    memory_cancelled: int = 0
    """Memory reads given up while waiting on `memory_hold`."""
    save_error: Exception | None = None
    save_hold: asyncio.Event | None = None
    """When set, writing the note waits on it (a slow folder, or another conversation saving)."""
    calls: list[str] = field(default_factory=list)
    """`memory`, `opened:<provider id>`, `save` and `closed:<provider id>`, as they happen."""
    saved: list[SessionRecord] = field(default_factory=list)
    saved_turns: list[tuple[Turn, ...]] = field(default_factory=list)
    """A copy of each saved record's turns as they were when saved: anything recorded after the
    save never reaches the note."""
    written: int = 0
    """Notes whose write went all the way through."""

    async def memory(self) -> str:
        self.calls.append("memory")
        if self.memory_hold:
            try:
                await self.memory_hold.wait()
            except asyncio.CancelledError:
                self.memory_cancelled += 1
                raise
        return self.remembered

    def conversation_opened(self, provider_id: str) -> None:
        self.calls.append(f"opened:{provider_id}")

    def conversation_closed(self, provider_id: str) -> None:
        self.calls.append(f"closed:{provider_id}")

    async def save_session(self, record: SessionRecord) -> None:
        self.calls.append("save")
        self.saved.append(record)
        self.saved_turns.append(copy.deepcopy(record.turns))
        if self.save_hold:
            await self.save_hold.wait()
        if self.save_error:
            raise self.save_error
        self.written += 1

    @property
    def opened(self) -> list[str]:
        return [c.removeprefix("opened:") for c in self.calls if c.startswith("opened:")]

    @property
    def closed(self) -> list[str]:
        return [c.removeprefix("closed:") for c in self.calls if c.startswith("closed:")]

    def turns(self) -> tuple[Turn, ...]:
        """The turns of the one note saved."""
        [turns] = self.saved_turns
        return turns


@pytest.fixture
def notebook() -> FakeNotebook:
    return FakeNotebook()


SHORT_GRACE_S = 0.05


@pytest.fixture
def short_grace(monkeypatch: pytest.MonkeyPatch) -> float:
    """Closing waits up to `CLOSE_GRACE_S` (10 s) for corrections and transcriptions in flight:
    tests wait 50 ms, unless they set their own."""
    monkeypatch.setattr(realtime_session, "CLOSE_GRACE_S", SHORT_GRACE_S, raising=False)
    return SHORT_GRACE_S


@pytest.fixture
def session(
    llm: LlmService,
    events: list[ServerEvent],
    audio: list[bytes],
    learner_service: LearnerService,
    speech: SpeechService,
    notebook: FakeNotebook,
    send_yields: bool,
    short_grace: float,
) -> ConversationSession:
    ticks = itertools.count()

    async def send(event: ServerEvent) -> None:
        if send_yields:
            await asyncio.sleep(0)
        events.append(event)

    async def send_audio(pcm: bytes) -> None:
        audio.append(pcm)

    # Each clock read advances 100 ms, so latencies are predictable.
    return ConversationSession(
        send=send,
        send_audio=send_audio,
        llm=llm,
        learner=learner_service,
        speech=speech,
        notebook=cast(NotebookService, notebook),
        clock=lambda: next(ticks) / 10,
        now=lambda: STARTED,
    )


async def _settle() -> None:
    for _ in range(50):
        await asyncio.sleep(0)


def _of[E](kind: type[E], events: list[ServerEvent]) -> list[E]:
    return [event for event in events if isinstance(event, kind)]


async def test_a_text_turn(session: ConversationSession, events: list[ServerEvent]) -> None:
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    # Nothing saved: the environment's registry entry and `VT_LLM_MODEL`.
    assert events[0] == SessionReady(
        level="B1", provider="Ollama Cloud (environment)", model="gpt-oss:120b"
    )
    assert events[1] == TranscriptFinal(
        turn_id="t1", text="I have went to the beach", source="text"
    )
    assert [e.text for e in _of(AssistantTextDelta, events)] == ["Nice", "! What did you do?"]
    assert _of(AssistantTextDone, events) == [
        AssistantTextDone(turn_id="t1", text="Nice! What did you do?")
    ]
    [metrics] = _of(TurnMetrics, events)
    assert metrics.first_token_ms is not None
    assert metrics.reply_ms >= metrics.first_token_ms
    [correction] = _of(Correction, events)
    assert correction.corrected == "I went to the beach"
    assert correction.items[0].explanation == "Pasado simple."


async def test_the_tutor_remembers_the_conversation(
    session: ConversationSession, chat: ScriptedChat
) -> None:
    await session.handle(SessionStart(topic="holidays"))
    await session.handle(InputText(text="Hello"))
    await _settle()
    await session.handle(InputText(text="I like the sea"))
    await _settle()

    replies = [m for m in chat.seen if "corrections as JSON" not in m[0].content]
    assert "Today's topic: holidays." in replies[-1][0].content
    assert [m.content for m in replies[-1][1:]] == [
        "Hello",
        "Nice! What did you do?",
        "I like the sea",
    ]


async def test_a_new_message_interrupts_the_reply(
    session: ConversationSession, chat: ScriptedChat, events: list[ServerEvent]
) -> None:
    chat.hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()

    await session.handle(InputText(text="Wait, one more thing"))
    chat.hold.set()
    await _settle()

    done = _of(AssistantTextDone, events)
    assert done[0] == AssistantTextDone(turn_id="t1", text="Nice", interrupted=True)
    assert done[1].turn_id == "t2"
    # Both messages are still corrected.
    assert sorted(c.turn_id for c in _of(Correction, events)) == ["t1", "t2"]


async def test_explicit_interrupt(
    session: ConversationSession, chat: ScriptedChat, events: list[ServerEvent]
) -> None:
    chat.hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()

    assert await session.handle(InputInterrupt())
    assert _of(AssistantTextDone, events)[-1].interrupted is True
    assert await session.handle(InputInterrupt())  # nothing to stop: fine


async def test_messages_before_start_are_rejected(
    session: ConversationSession, events: list[ServerEvent]
) -> None:
    await session.handle(InputText(text="Hello"))

    assert events == [
        ErrorEvent(code="not_started", message="Send session.start first.", retryable=False)
    ]


async def test_provider_failures_are_reported(
    session: ConversationSession, chat: ScriptedChat, events: list[ServerEvent]
) -> None:
    chat.reply_error = ProviderError("auth", "The provider rejected the API key (HTTP 401).")
    chat.correction_error = ProviderError("auth", "nope")
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()

    assert _of(ErrorEvent, events) == [
        ErrorEvent(
            code="llm_failed",
            message="The provider rejected the API key (HTTP 401).",
            retryable=True,
        )
    ]
    assert _of(Correction, events) == []


async def test_unusable_corrections_are_skipped(
    session: ConversationSession, chat: ScriptedChat, events: list[ServerEvent]
) -> None:
    chat.correction = "I think it is fine!"
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()

    assert _of(Correction, events) == []
    assert len(_of(AssistantTextDone, events)) == 1


async def test_an_empty_reply_has_no_first_token(
    session: ConversationSession, chat: ScriptedChat, events: list[ServerEvent]
) -> None:
    chat.reply = ()
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()

    assert _of(TurnMetrics, events)[0].first_token_ms is None


async def test_ending_stops_everything(
    session: ConversationSession, chat: ScriptedChat, events: list[ServerEvent]
) -> None:
    chat.hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))

    assert await session.handle(SessionEnd()) is False
    chat.hold.set()
    await _settle()

    assert _of(TurnMetrics, events) == []
    assert _of(Correction, events) == []


HALF_A_SECOND = bytes(16_000)


def _speak(session: ConversationSession, pcm: bytes = HALF_A_SECOND) -> None:
    for start in range(0, len(pcm), 640):
        session.audio(pcm[start : start + 640])


async def test_a_spoken_turn(
    session: ConversationSession, stt: FakeStt, events: list[ServerEvent]
) -> None:
    await session.handle(SessionStart())
    _speak(session)
    await session.handle(InputCommit())
    await _settle()

    [transcript] = _of(TranscriptFinal, events)
    assert (transcript.text, transcript.source) == ("I have went to the beach", "voice")
    assert transcript.stt_ms == 100  # one clock tick
    assert stt.heard[0].startswith(b"RIFF")
    assert stt.asked == [
        (SPEECH.recognition.server_model, transcription_timeout_s(duration_s(len(HALF_A_SECOND))))
    ]
    assert len(_of(Correction, events)) == 1
    assert len(_of(AssistantTextDone, events)) == 1


async def test_each_turn_starts_with_fresh_audio(
    session: ConversationSession, stt: FakeStt
) -> None:
    await session.handle(SessionStart())
    _speak(session)
    await session.handle(InputCommit())
    _speak(session)
    await session.handle(InputCommit())
    await _settle()

    assert [len(wav) for wav in stt.heard] == [len(stt.heard[0])] * 2


async def test_a_recording_must_be_speech_length(
    session: ConversationSession, events: list[ServerEvent]
) -> None:
    await session.handle(SessionStart())
    _speak(session, bytes(6_400))  # 0.2 s
    await session.handle(InputCommit())

    assert [e.code for e in _of(ErrorEvent, events)] == ["audio_too_short"]
    assert _of(TranscriptFinal, events) == []


async def test_a_long_turn_is_cut_not_lost(
    session: ConversationSession,
    saved_speech: SavedSpeech,
    speech: SpeechService,
    stt: FakeStt,
    events: list[ServerEvent],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    saved_speech.saved = DEFAULTS.model_copy(update={"max_turn_s": 30})
    recorded: list[float] = []
    transcribe = speech.transcribe

    async def spy(wav: bytes, audio_s: float, recognition: Recognition) -> str:
        recorded.append(audio_s)
        return await transcribe(wav, audio_s, recognition)

    monkeypatch.setattr(speech, "transcribe", spy)
    await session.handle(SessionStart())
    _speak(session, bytes(32_000 * 31))
    await session.handle(InputCommit())
    await _settle()

    [transcript] = _of(TranscriptFinal, events)
    assert transcript.cut is True
    assert _of(ErrorEvent, events) == []
    assert recorded == [30.0]
    assert stt.asked == [("whisper", transcription_timeout_s(30.0))]
    assert len(stt.heard[0]) == 44 + 32_000 * 30  # a WAV header, then exactly 30 s


async def test_a_chunk_across_the_limit_is_trimmed_to_it(
    session: ConversationSession,
    saved_speech: SavedSpeech,
    stt: FakeStt,
    events: list[ServerEvent],
) -> None:
    saved_speech.saved = DEFAULTS.model_copy(update={"max_turn_s": 30})
    await session.handle(SessionStart())
    session.audio(bytes(32_000 * 29 + 16_000))  # 29.5 s
    session.audio(bytes(32_000))  # 1 s, of which 0.5 s fits
    await session.handle(InputCommit())
    await _settle()

    assert len(stt.heard[0]) == 44 + 32_000 * 30
    assert _of(TranscriptFinal, events)[0].cut is True


async def test_a_sample_split_across_chunks_stays_aligned(
    session: ConversationSession, stt: FakeStt, events: list[ServerEvent]
) -> None:
    await session.handle(SessionStart())
    session.audio(bytes(16_000) + bytes([1, 2, 3]))
    session.audio(bytes([4, 5, 6]))
    await session.handle(InputCommit())
    await _settle()

    assert stt.heard[0][-6:] == bytes([1, 2, 3, 4, 5, 6])
    assert _of(TranscriptFinal, events)[0].cut is False


async def test_the_cut_lands_on_the_limit_after_a_split_sample(
    session: ConversationSession, saved_speech: SavedSpeech, stt: FakeStt
) -> None:
    saved_speech.saved = DEFAULTS.model_copy(update={"max_turn_s": 30})
    await session.handle(SessionStart())
    session.audio(bytes(31_999))  # an odd count: the buffer is mid-sample
    session.audio(bytes(32_000 * 30))
    await session.handle(InputCommit())
    await _settle()

    assert len(stt.heard[0]) == 44 + 32_000 * 30


async def test_audio_after_the_cut_is_ignored(
    session: ConversationSession, saved_speech: SavedSpeech, stt: FakeStt
) -> None:
    saved_speech.saved = DEFAULTS.model_copy(update={"max_turn_s": 30})
    await session.handle(SessionStart())
    session.audio(bytes(32_000 * 29 + 16_000))
    session.audio(bytes(32_000))  # cut at 30 s
    session.audio(bytes(640))  # would fit if the buffer had room: it has none
    session.audio(bytes(32_000 * 29))
    await session.handle(InputCommit())
    await _settle()

    assert len(stt.heard[0]) == 44 + 32_000 * 30


async def test_a_turn_within_the_limit_is_not_cut(
    session: ConversationSession, events: list[ServerEvent]
) -> None:
    await session.handle(SessionStart())
    _speak(session)
    await session.handle(InputCommit())
    await _settle()

    assert _of(TranscriptFinal, events)[0].cut is False


async def test_audio_sent_before_start_does_not_leak_into_the_next_turn(
    session: ConversationSession, events: list[ServerEvent], stt: FakeStt
) -> None:
    _speak(session, bytes(32_000 * 121))
    await session.handle(InputCommit())  # not started: the audio is dropped
    await session.handle(SessionStart())
    _speak(session)
    await session.handle(InputCommit())
    await _settle()

    assert [e.code for e in _of(ErrorEvent, events)] == ["not_started"]
    assert _of(TranscriptFinal, events)[0].cut is False


async def test_session_uses_the_chosen_voice(
    session: ConversationSession, saved_speech: SavedSpeech, tts: FakeTts
) -> None:
    saved_speech.saved = DEFAULTS.model_copy(update={"tts_voice": "bf_emma", "tts_speed": 1.2})
    await session.handle(SessionStart(speak=True))
    await session.handle(InputText(text="Hello"))
    await _settle()

    assert tts.said
    assert tts.voices == [VoiceChoice("kokoro", "bf_emma", 1.2)] * len(tts.said)


async def test_missing_model_warns_at_start(
    session: ConversationSession, speech: SpeechService, events: list[ServerEvent]
) -> None:
    speech.for_session = AsyncMock(  # type: ignore[method-assign]
        return_value=replace(SPEECH, missing=("recognition", "voice"))
    )
    await session.handle(SessionStart())

    first, second = _of(ErrorEvent, events)
    assert (first.code, first.retryable) == ("speech_model_missing", True)
    assert "speech recognition" in first.message
    assert "default is used" in first.message
    assert "Settings → Voice" in first.message
    assert "the tutor's voice" in second.message
    assert isinstance(events[0], SessionReady)  # the session still starts


async def test_nothing_is_missing_by_default(
    session: ConversationSession, events: list[ServerEvent]
) -> None:
    await session.handle(SessionStart())

    assert _of(ErrorEvent, events) == []


async def test_speech_recognition_failures(
    session: ConversationSession, stt: FakeStt, events: list[ServerEvent]
) -> None:
    await session.handle(SessionStart())
    stt.error = ProviderError("connection", "Could not connect to http://localhost:8000/v1.")
    _speak(session)
    await session.handle(InputCommit())
    await _settle()
    stt.error, stt.text = None, ""
    _speak(session)
    await session.handle(InputCommit())
    await _settle()

    errors = _of(ErrorEvent, events)
    assert [e.code for e in errors] == ["stt_failed", "no_speech"]
    assert errors[0].message.endswith("Could not connect to http://localhost:8000/v1.")


async def test_audio_before_start_is_rejected(
    session: ConversationSession, events: list[ServerEvent]
) -> None:
    _speak(session)
    await session.handle(InputCommit())

    assert [e.code for e in _of(ErrorEvent, events)] == ["not_started"]


async def test_ending_stops_a_transcription(
    session: ConversationSession, stt: FakeStt, events: list[ServerEvent]
) -> None:
    stt.hold = asyncio.Event()
    await session.handle(SessionStart())
    _speak(session)
    await session.handle(InputCommit())
    await _settle()

    await session.handle(SessionEnd())
    stt.hold.set()
    await _settle()

    assert _of(TranscriptFinal, events) == []


async def test_the_tutor_speaks_each_sentence_as_it_is_written(
    session: ConversationSession,
    chat: ScriptedChat,
    tts: FakeTts,
    events: list[ServerEvent],
    audio: list[bytes],
) -> None:
    chat.reply = ("Nice! ", "What did you do?")
    chat.hold = asyncio.Event()
    await session.handle(SessionStart(speak=True))
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    # The first sentence is spoken while the model is still writing the second.
    assert (tts.said, audio) == (["Nice!"], [b"Nice!"])
    chat.hold.set()
    await _settle()

    assert tts.said == ["Nice!", "What did you do?"]
    assert tts.voices == [SPEECH.voice, SPEECH.voice]
    assert audio == [b"Nice!", b"What", b"did", b"you", b"do?"]
    kinds = [event.type for event in events if event.type.startswith(("assistant.", "turn."))]
    assert kinds == [
        "assistant.text.delta",
        "assistant.audio.started",
        "assistant.text.delta",
        "assistant.text.done",
        "assistant.audio.done",
        "turn.metrics",
    ]
    assert _of(AssistantAudioStarted, events) == [
        AssistantAudioStarted(turn_id="t1", sample_rate=24_000)
    ]
    assert _of(AssistantAudioDone, events) == [AssistantAudioDone(turn_id="t1")]
    [metrics] = _of(TurnMetrics, events)
    assert metrics.first_audio_ms is not None
    assert metrics.first_token_ms is not None
    assert metrics.first_audio_ms > metrics.first_token_ms


async def test_replies_are_silent_unless_the_learner_asks(
    session: ConversationSession, tts: FakeTts, events: list[ServerEvent], audio: list[bytes]
) -> None:
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()

    assert (tts.said, audio, _of(AssistantAudioStarted, events)) == ([], [], [])
    assert _of(TurnMetrics, events)[0].first_audio_ms is None


async def test_the_voice_can_be_switched_on_during_the_session(
    session: ConversationSession, tts: FakeTts
) -> None:
    assert await session.handle(SessionUpdate(speak=True))  # before start: kept for later
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()
    await session.handle(SessionUpdate(speak=True))
    await session.handle(InputText(text="Hello again"))
    await _settle()

    assert tts.said == ["Nice!", "What did you do?"]  # the second reply only


async def test_interrupting_stops_the_voice(
    session: ConversationSession, tts: FakeTts, events: list[ServerEvent], audio: list[bytes]
) -> None:
    tts.hold = asyncio.Event()
    await session.handle(SessionStart(speak=True))
    await session.handle(InputText(text="Hello"))
    await _settle()

    await session.handle(InputInterrupt())
    tts.hold.set()
    await _settle()

    assert audio == [b"Nice!", b"What"]
    assert _of(AssistantAudioDone, events) == [AssistantAudioDone(turn_id="t1", interrupted=True)]
    assert _of(TurnMetrics, events) == []


async def test_interrupting_while_writing_stops_the_voice_too(
    session: ConversationSession, chat: ScriptedChat, events: list[ServerEvent]
) -> None:
    chat.reply = ("Nice! ", "What did you do?")
    chat.hold = asyncio.Event()
    await session.handle(SessionStart(speak=True))
    await session.handle(InputText(text="Hello"))
    await _settle()

    await session.handle(InputInterrupt())

    assert _of(AssistantTextDone, events)[-1].interrupted is True
    assert _of(AssistantAudioDone, events) == [AssistantAudioDone(turn_id="t1", interrupted=True)]


@pytest.mark.parametrize(("fail_after", "spoken"), [(0, False), (1, True)])
async def test_a_voice_failure_leaves_the_text_reply(
    session: ConversationSession,
    chat: ScriptedChat,
    tts: FakeTts,
    events: list[ServerEvent],
    fail_after: int,
    spoken: bool,
) -> None:
    tts.error = ProviderError("connection", "Could not connect to http://localhost:8000/v1.")
    tts.fail_after = fail_after
    chat.reply = ("Nice to meet you!",)
    await session.handle(SessionStart(speak=True))
    await session.handle(InputText(text="Hello"))
    await _settle()

    [error] = _of(ErrorEvent, events)
    assert error.code == "tts_failed"
    assert error.message.endswith("Could not connect to http://localhost:8000/v1.")
    assert _of(AssistantTextDone, events)[0].text == "Nice to meet you!"
    assert len(_of(AssistantAudioDone, events)) == int(spoken)
    assert (_of(TurnMetrics, events)[0].first_audio_ms is not None) == spoken


async def test_a_failed_reply_is_not_spoken(
    session: ConversationSession, chat: ScriptedChat, tts: FakeTts
) -> None:
    chat.reply_error = ProviderError("auth", "nope")
    await session.handle(SessionStart(speak=True))
    await session.handle(InputText(text="Hello"))
    await _settle()

    assert tts.said == []


async def test_interrupting_before_the_voice_starts(
    session: ConversationSession, chat: ScriptedChat, events: list[ServerEvent]
) -> None:
    chat.hold = asyncio.Event()  # after "Nice", before the sentence ends
    await session.handle(SessionStart(speak=True))
    await session.handle(InputText(text="Hello"))
    await _settle()

    await session.handle(InputInterrupt())

    assert _of(AssistantAudioStarted, events) == []
    assert _of(AssistantAudioDone, events) == []


async def test_only_words_are_spoken(
    session: ConversationSession, chat: ScriptedChat, tts: FakeTts
) -> None:
    chat.reply = ("**Nice!** ", "🙂")
    await session.handle(SessionStart(speak=True))
    await session.handle(InputText(text="Hello"))
    await _settle()

    assert tts.said == ["Nice!"]


# ---------------------------------------------------------------- the speech recognition engine


def _on_the_gpu(speech: SpeechService) -> None:
    speech.for_session = AsyncMock(return_value=ON_THE_GPU)  # type: ignore[method-assign]


async def _say(session: ConversationSession) -> None:
    _speak(session)
    await session.handle(InputCommit())


@pytest.mark.parametrize(
    ("problem", "label", "message"),
    [
        ("stopped", None, GPU_UNAVAILABLE),
        (
            "no_models_dir",
            None,
            "whisper.cpp (GPU) needs VT_SPEECH_MODELS_DIR, the models folder it shares with the "
            "api: Speaches transcribes this conversation (see docs/configuration.md).",
        ),
        (
            "no_model",
            None,
            "No whisper.cpp (GPU) model is downloaded: Speaches transcribes this conversation. "
            "Download one in Settings → Voice, or run `just voice gpu`.",
        ),
        (
            "load_failed",
            "Whisper medium (English, 5-bit)",
            "whisper.cpp (GPU) could not load Whisper medium (English, 5-bit), perhaps for lack "
            "of GPU memory: Speaches transcribes this conversation. Choose a smaller GPU model "
            "in Settings → Voice.",
        ),
    ],
)
async def test_start_says_why_the_gpu_does_not_transcribe(
    session: ConversationSession,
    speech: SpeechService,
    events: list[ServerEvent],
    problem: GpuProblem,
    label: str | None,
    message: str,
) -> None:
    """Review Focus 3 and 4: whisper.cpp is saved, but cannot transcribe this conversation."""
    speech.for_session = AsyncMock(  # type: ignore[method-assign]
        return_value=replace(SPEECH, gpu_problem=problem, gpu_model_label=label)
    )

    await session.handle(SessionStart())

    assert isinstance(events[0], SessionReady)  # the session still starts
    assert _of(ErrorEvent, events) == [
        ErrorEvent(code="speech_engine_unavailable", message=message, retryable=True)
    ]


async def test_a_turn_on_the_gpu(
    session: ConversationSession,
    speech: SpeechService,
    gpu: FakeGpu,
    stt: FakeStt,
    events: list[ServerEvent],
) -> None:
    _on_the_gpu(speech)
    await session.handle(SessionStart())
    await _say(session)
    await _settle()

    assert gpu.asked == [GPU_PATH]
    assert stt.asked == []
    assert [t.text for t in _of(TranscriptFinal, events)] == ["I have gone to the beach"]
    assert _of(ErrorEvent, events) == []


async def test_gpu_unreachable_mid_conversation_switches_to_speaches_once(
    session: ConversationSession,
    speech: SpeechService,
    gpu: FakeGpu,
    stt: FakeStt,
    events: list[ServerEvent],
) -> None:
    """Review Focus 2: the GPU server died after the conversation started."""
    _on_the_gpu(speech)
    gpu.error = EngineUnreachable("http://localhost:8002/v1")
    await session.handle(SessionStart())
    await _say(session)
    await _settle()
    await _say(session)
    await _settle()

    assert gpu.asked == [GPU_PATH]  # the second turn goes straight to Speaches
    assert [model for model, _ in stt.asked] == ["whisper", "whisper"]
    assert [t.text for t in _of(TranscriptFinal, events)] == ["I have went to the beach"] * 2
    assert _of(ErrorEvent, events) == [
        ErrorEvent(code="speech_engine_unavailable", message=GPU_STOPPED, retryable=True)
    ]


@pytest.mark.parametrize("send_yields", [True])
async def test_two_turns_losing_the_gpu_together_warn_once(
    session: ConversationSession,
    speech: SpeechService,
    gpu: FakeGpu,
    stt: FakeStt,
    events: list[ServerEvent],
) -> None:
    """The warning's send yields, so the second turn runs while the first one warns: only a
    switch made before that send keeps it from warning too."""
    _on_the_gpu(speech)
    gpu.error = EngineUnreachable("http://localhost:8002/v1")
    gpu.hold = asyncio.Event()
    await session.handle(SessionStart())
    await _say(session)
    await _say(session)
    await _settle()  # both turns wait on the GPU

    gpu.hold.set()
    await _settle()

    assert gpu.asked == [GPU_PATH, GPU_PATH]
    assert len(stt.asked) == 2
    assert len(_of(TranscriptFinal, events)) == 2
    assert [e.code for e in _of(ErrorEvent, events)] == ["speech_engine_unavailable"]


async def test_gpu_read_timeout_is_stt_failed(
    session: ConversationSession,
    speech: SpeechService,
    gpu: FakeGpu,
    stt: FakeStt,
    events: list[ServerEvent],
) -> None:
    """Review Focus 2: a server that is up but slow, or answers with an error, is no reason
    to leave it."""
    _on_the_gpu(speech)
    gpu.error = ProviderError("connection", "http://localhost:8002/v1 did not answer in time.")
    await session.handle(SessionStart())
    await _say(session)
    await _settle()
    gpu.error = None
    await _say(session)
    await _settle()

    assert gpu.asked == [GPU_PATH, GPU_PATH]
    assert stt.asked == []
    [error] = _of(ErrorEvent, events)
    assert (error.code, error.retryable) == ("stt_failed", True)
    assert error.message.endswith("did not answer in time.")
    assert len(_of(TranscriptFinal, events)) == 1


async def test_speaches_unreachable_is_stt_failed(
    session: ConversationSession, stt: FakeStt, events: list[ServerEvent]
) -> None:
    """Speaches has no fallback: the turn fails, and the next one tries it again."""
    stt.error = EngineUnreachable("http://localhost:8000/v1")
    await session.handle(SessionStart())
    await _say(session)
    await _settle()

    assert [e.code for e in _of(ErrorEvent, events)] == ["stt_failed"]


# ---------------------------------------------------------------- a model per task

HAIKU_CORRECTION = json.dumps(
    {
        "corrected": "I went to the beach yesterday",
        "items": [
            {
                "original": "have went",
                "suggestion": "went",
                "kind": "grammar",
                "explanation": "Haiku lo corrige.",
            }
        ],
    }
)


def _sonnet_and_haiku(
    saved_llm: SavedLlm, models: dict[str, ScriptedChat]
) -> tuple[ScriptedChat, ScriptedChat]:
    """Saves Conversation on Anthropic at work with "sonnet", and Corrections on the same
    provider (one key) with "haiku". Each model answers both kinds of prompt in its own words,
    so the events show which one served which call."""
    sonnet = ScriptedChat(reply=("Sonnet", " replies."), correction=CORRECTION)
    haiku = ScriptedChat(reply=("Haiku", " replies."), correction=HAIKU_CORRECTION)
    models |= {"sonnet": sonnet, "haiku": haiku}
    saved_llm.saved = SavedLlmSettings(
        providers=(WORK,),
        tasks={
            "conversation": TaskAssignment("work", "sonnet"),
            "corrections": TaskAssignment("work", "haiku"),
        },
    )
    return sonnet, haiku


def _is_correction_prompt(messages: list[ChatMessage]) -> bool:
    return "corrections as JSON" in messages[0].content


def _session_warnings(caplog: pytest.LogCaptureFixture) -> list[logging.LogRecord]:
    return [
        record
        for record in caplog.records
        if record.name == "vt_api.realtime.session" and record.levelno == logging.WARNING
    ]


async def test_reply_and_correction_use_their_own_models(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    built: list[ProviderConfig],
    events: list[ServerEvent],
) -> None:
    sonnet, haiku = _sonnet_and_haiku(saved_llm, models)

    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    # The reply streamed from "sonnet", the correction from "haiku".
    assert [e.text for e in _of(AssistantTextDelta, events)] == ["Sonnet", " replies."]
    assert _of(AssistantTextDone, events) == [
        AssistantTextDone(turn_id="t1", text="Sonnet replies.")
    ]
    [correction] = _of(Correction, events)
    assert correction.corrected == "I went to the beach yesterday"
    assert [_is_correction_prompt(m) for m in sonnet.seen] == [False]
    assert [_is_correction_prompt(m) for m in haiku.seen] == [True]
    # Both models were built from the one registered provider, with its one key.
    assert {config.model for config in built} == {"sonnet", "haiku"}
    assert {(c.kind, c.base_url) for c in built} == {("anthropic", "https://api.anthropic.com")}
    assert all(c.api_key.get_secret_value() == WORK_KEY for c in built)


async def test_session_ready_names_the_registered_provider(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
) -> None:
    _sonnet_and_haiku(saved_llm, models)

    await session.handle(SessionStart())

    # The registered provider's name, and the conversation's model (not the corrections').
    assert events == [SessionReady(level="B1", provider="Anthropic at work", model="sonnet")]


@pytest.mark.parametrize(
    "corrections_key",
    [
        pytest.param(CORRECTIONS_KEY, id="key-rejected"),
        pytest.param("", id="required-key-dropped"),
    ],
)
async def test_corrections_failed_once_when_models_differ(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
    caplog: pytest.LogCaptureFixture,
    corrections_key: str,
) -> None:
    """Review Focus 5: Corrections is on its own provider, OpenAI, which fails on every call:
    its key is rejected, or its required key was dropped (e.g. it could not be decrypted). The
    session still starts and replies; the learner is told once, without a key."""
    sonnet = ScriptedChat()
    failing = ScriptedChat(reply_error=_rejected(), correction_error=_rejected())
    models |= {"sonnet": sonnet, "gpt-5-mini": failing}
    grader = RegisteredProvider(
        "grader", "OpenAI", "openai", "https://api.openai.com/v1", SecretStr(corrections_key)
    )
    saved_llm.saved = SavedLlmSettings(
        providers=(WORK, grader),
        tasks={
            "conversation": TaskAssignment("work", "sonnet"),
            "corrections": TaskAssignment("grader", "gpt-5-mini"),
        },
    )
    caplog.set_level(logging.WARNING, logger="vt_api.realtime.session")

    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    assert isinstance(events[0], SessionReady)  # the session still starts
    assert _of(ErrorEvent, events) == [CORRECTIONS_FAILED]  # on the first failed correction

    await session.handle(InputText(text="I have saw a dolphin"))
    await _settle()

    assert _of(ErrorEvent, events) == [CORRECTIONS_FAILED]  # once per session
    assert _of(AssistantTextDone, events) == [
        AssistantTextDone(turn_id="t1", text="Nice! What did you do?"),
        AssistantTextDone(turn_id="t2", text="Nice! What did you do?"),
    ]
    assert _of(Correction, events) == []
    # Each turn still asked for its correction, and each skipped one is logged, as today.
    assert [_is_correction_prompt(m) for m in failing.seen] == [True, True]
    assert len(_session_warnings(caplog)) == 2
    keys = [key for key in (ENV_KEY, WORK_KEY, corrections_key) if key]
    leaked = any(key in event.model_dump_json() for event in events for key in keys) or any(
        key in caplog.text for key in keys
    )
    assert not leaked


@pytest.mark.parametrize(
    "corrections",
    [
        pytest.param(None, id="same-as-conversation"),
        pytest.param(TaskAssignment(ENVIRONMENT_PROVIDER_ID, ENV_MODEL), id="same-pair-chosen"),
    ],
)
@pytest.mark.parametrize(
    "reply_fails", [pytest.param(True, id="reply-fails"), pytest.param(False, id="reply-works")]
)
async def test_no_corrections_failed_when_same_pair(
    session: ConversationSession,
    saved_llm: SavedLlm,
    chat: ScriptedChat,
    events: list[ServerEvent],
    corrections: TaskAssignment | None,
    reply_fails: bool,
) -> None:
    """Both tasks resolve to the same provider and model, by following the conversation or by
    choosing that same pair: the conversation's own `llm_failed` reports a failure of that
    model. The comparison is made at session start, so it does not wait for the reply's
    outcome: a correction that fails while the reply works is not reported either."""
    if corrections is not None:
        saved_llm.saved = SavedLlmSettings(
            providers=(),
            tasks={
                "conversation": TaskAssignment(ENVIRONMENT_PROVIDER_ID, ENV_MODEL),
                "corrections": corrections,
            },
        )
    chat.correction_error = _rejected()
    if reply_fails:
        chat.reply_error = _rejected()

    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()
    await session.handle(InputText(text="I have saw a dolphin"))
    await _settle()

    expected = ["llm_failed", "llm_failed"] if reply_fails else []
    assert [e.code for e in _of(ErrorEvent, events)] == expected
    assert _of(Correction, events) == []
    assert len(_of(AssistantTextDone, events)) == (0 if reply_fails else 2)


async def test_malformed_correction_json_stays_silent(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Malformed JSON is the model's answer, not a configuration problem: it is skipped with a
    warning, as today, even when Corrections has a model of its own."""
    _, haiku = _sonnet_and_haiku(saved_llm, models)
    haiku.correction = "I think it is fine!"
    caplog.set_level(logging.WARNING, logger="vt_api.realtime.session")

    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    assert _of(ErrorEvent, events) == []
    assert _of(Correction, events) == []
    assert _of(AssistantTextDone, events) == [
        AssistantTextDone(turn_id="t1", text="Sonnet replies.")
    ]
    assert len(_session_warnings(caplog)) == 1


# ---------------------------------------------------------------- a model per task: audit

GRADER_KEY = "fake" * 3 + "grad"
GRADER = RegisteredProvider(
    "grader", "OpenAI", "openai", "https://api.openai.com/v1", SecretStr(GRADER_KEY)
)
"""Corrections' own provider in the audit tests."""


def _failing_corrections(
    saved_llm: SavedLlm, models: dict[str, ScriptedChat]
) -> tuple[ScriptedChat, ScriptedChat]:
    """Saves Conversation on Anthropic at work with "sonnet", and Corrections on its own
    provider, OpenAI with "gpt-5-mini", which rejects the key on every call."""
    sonnet = ScriptedChat(reply=("Sonnet", " replies."))
    grader = ScriptedChat(reply_error=_rejected(), correction_error=_rejected())
    models |= {"sonnet": sonnet, "gpt-5-mini": grader}
    saved_llm.saved = SavedLlmSettings(
        providers=(WORK, GRADER),
        tasks={
            "conversation": TaskAssignment("work", "sonnet"),
            "corrections": TaskAssignment("grader", "gpt-5-mini"),
        },
    )
    return sonnet, grader


def _another_session(
    llm: LlmService,
    learner_service: LearnerService,
    speech: SpeechService,
    events: list[ServerEvent],
    notebook: FakeNotebook | None = None,
) -> ConversationSession:
    """A second socket on the same services: a reconnect, or another window."""

    async def send(event: ServerEvent) -> None:
        events.append(event)

    async def send_audio(pcm: bytes) -> None:
        pass

    return ConversationSession(
        send=send,
        send_audio=send_audio,
        llm=llm,
        learner=learner_service,
        speech=speech,
        notebook=cast(NotebookService, notebook or FakeNotebook()),
    )


def _reported(error: ProviderError) -> ErrorEvent:
    return ErrorEvent(
        code="corrections_failed",
        message=(
            f"Corrections are unavailable: {error.message} Check the Corrections task in "
            "Settings → Language model."
        ),
        retryable=True,
    )


FAILURES: dict[str, Callable[[], ProviderError]] = {
    "auth": lambda: from_status(401, ""),
    "not_found": lambda: from_status(404, ""),
    "rate_limited": lambda: from_status(429, ""),
    "bad_request": lambda: from_status(400, "max_tokens is too large for this model"),
    "unavailable": lambda: from_status(503, "overloaded"),
    "connection": lambda: connection_failed("https://api.anthropic.com"),
    "connection-timeout": lambda: timed_out("https://api.anthropic.com"),
}
"""A failure of each reason, worded as the adapters word it."""


def test_the_failures_cover_every_reason() -> None:
    """A new `ProviderErrorReason` must join the tests below."""
    assert {failure().reason for failure in FAILURES.values()} == set(
        get_args(ProviderErrorReason.__value__)
    )


@pytest.mark.parametrize("failure", FAILURES.values(), ids=FAILURES.keys())
async def test_any_provider_failure_of_corrections_is_reported_once(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
    failure: Callable[[], ProviderError],
) -> None:
    """Corrections on another model of the conversation's provider (one key, two models): every
    kind of provider failure is reported, once, with the adapter's message."""
    _, haiku = _sonnet_and_haiku(saved_llm, models)
    error = failure()
    haiku.correction_error = error

    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()
    await session.handle(InputText(text="I have saw a dolphin"))
    await _settle()

    assert _of(ErrorEvent, events) == [_reported(error)]
    assert [d.text for d in _of(AssistantTextDone, events)] == ["Sonnet replies."] * 2
    assert _of(Correction, events) == []


@pytest.mark.parametrize(
    "corrections",
    [
        pytest.param(None, id="same-as-conversation"),
        pytest.param(TaskAssignment("work", "sonnet"), id="same-pair-chosen"),
    ],
)
@pytest.mark.parametrize("failure", FAILURES.values(), ids=FAILURES.keys())
async def test_no_provider_failure_is_reported_on_the_conversations_pair(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
    failure: Callable[[], ProviderError],
    corrections: TaskAssignment | None,
) -> None:
    """Corrections resolve to the conversation's provider and model: whatever the failure, and
    even while the replies work, it is never `corrections_failed`."""
    sonnet = ScriptedChat(reply=("Sonnet", " replies."), correction_error=failure())
    models["sonnet"] = sonnet
    tasks: dict[LlmTask, TaskAssignment] = {"conversation": TaskAssignment("work", "sonnet")}
    if corrections is not None:
        tasks["corrections"] = corrections
    saved_llm.saved = SavedLlmSettings(providers=(WORK,), tasks=tasks)

    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()
    await session.handle(InputText(text="I have saw a dolphin"))
    await _settle()

    assert _of(ErrorEvent, events) == []
    assert [d.text for d in _of(AssistantTextDone, events)] == ["Sonnet replies."] * 2
    assert sorted(_is_correction_prompt(m) for m in sonnet.seen) == [False, False, True, True]


async def test_the_same_model_on_another_provider_is_another_pair(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    built: list[ProviderConfig],
    events: list[ServerEvent],
) -> None:
    """Corrections name the conversation's model on another registered provider (a proxy, say):
    the pair is compared by provider id too, so its failures are reported."""
    sonnet = ScriptedChat(reply=("Sonnet", " replies."), correction_error=_rejected())
    models["sonnet"] = sonnet
    proxy = RegisteredProvider(
        "proxy", "Proxy", "anthropic_compatible", "http://proxy.lan", SecretStr(GRADER_KEY)
    )
    saved_llm.saved = SavedLlmSettings(
        providers=(WORK, proxy),
        tasks={
            "conversation": TaskAssignment("work", "sonnet"),
            "corrections": TaskAssignment("proxy", "sonnet"),
        },
    )

    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    assert _of(ErrorEvent, events) == [CORRECTIONS_FAILED]
    assert [(c.base_url, c.model) for c in built] == [
        ("https://api.anthropic.com", "sonnet"),
        ("http://proxy.lan", "sonnet"),
    ]


@pytest.mark.parametrize("send_yields", [True])
async def test_two_corrections_failing_together_report_once(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Both corrections fail in the same turn of the loop, and the report's send yields, so the
    second failure is handled while the first is being reported: only a flag set before that
    send keeps it from reporting too."""
    _, grader = _failing_corrections(saved_llm, models)
    grader.hold = asyncio.Event()
    caplog.set_level(logging.WARNING, logger="vt_api.realtime.session")
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await session.handle(InputText(text="I have saw a dolphin"))
    await _settle()  # both corrections wait on the grader

    assert [_is_correction_prompt(m) for m in grader.seen] == [True, True]
    grader.hold.set()
    await _settle()

    assert _of(ErrorEvent, events) == [CORRECTIONS_FAILED]
    assert len(_session_warnings(caplog)) == 2  # each skipped correction is still logged


async def test_each_session_reports_its_own_corrections_failure(
    session: ConversationSession,
    llm: LlmService,
    learner_service: LearnerService,
    speech: SpeechService,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
) -> None:
    """The flag belongs to the session: another window open at the same time, and a reconnect
    after the first one ends, report the failure again (each once)."""
    _failing_corrections(saved_llm, models)
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    beside: list[ServerEvent] = []
    other_window = _another_session(llm, learner_service, speech, beside)
    await other_window.handle(SessionStart())
    for text in ("I have saw a dolphin", "I have ate fish"):
        await other_window.handle(InputText(text=text))
        await _settle()
    await other_window.handle(SessionEnd())
    assert await session.handle(SessionEnd()) is False

    after: list[ServerEvent] = []
    reconnected = _another_session(llm, learner_service, speech, after)
    await reconnected.handle(SessionStart())
    for text in ("I have went home", "I have slept"):
        await reconnected.handle(InputText(text=text))
        await _settle()

    assert _of(ErrorEvent, events) == [CORRECTIONS_FAILED]
    assert _of(ErrorEvent, beside) == [CORRECTIONS_FAILED]
    assert _of(ErrorEvent, after) == [CORRECTIONS_FAILED]


async def test_session_ready_names_the_provider_as_the_user_typed_it(
    session: ConversationSession,
    llm: LlmService,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
) -> None:
    """Registered through the service, as the API does: the name keeps the user's case and
    inner spaces; only the surrounding spaces go."""
    models["sonnet"] = ScriptedChat()
    view = await llm.add_provider(
        ProviderCreate(
            name="  my CLAUDE  at Work ",
            kind="anthropic",
            base_url="https://api.anthropic.com",
            api_key=WORK_KEY,
        )
    )
    [added] = [p for p in view.providers if not p.from_environment]
    await llm.assign_task("conversation", TaskInput(provider_id=added.id, model="sonnet"))

    await session.handle(SessionStart())

    assert events == [SessionReady(level="B1", provider="my CLAUDE  at Work", model="sonnet")]


async def test_a_dangling_conversation_task_falls_back_to_the_environment(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    chat: ScriptedChat,
    events: list[ServerEvent],
    caplog: pytest.LogCaptureFixture,
) -> None:
    """The conversation's provider was removed by hand from the database: the task is dropped
    at load, and the header names the environment's provider and `VT_LLM_MODEL`. Corrections,
    still on a registered provider, keep their own model."""
    _, haiku = _sonnet_and_haiku(saved_llm, models)
    saved_llm.saved = SavedLlmSettings(
        providers=(WORK,),
        tasks={
            "conversation": TaskAssignment("gone", "sonnet"),
            "corrections": TaskAssignment("work", "haiku"),
        },
    )
    caplog.set_level(logging.WARNING, logger="vt_api.services.llm")

    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    assert events[0] == SessionReady(
        level="B1", provider="Ollama Cloud (environment)", model=ENV_MODEL
    )
    assert [d.text for d in _of(AssistantTextDone, events)] == ["Nice! What did you do?"]
    assert [c.corrected for c in _of(Correction, events)] == ["I went to the beach yesterday"]
    assert [_is_correction_prompt(m) for m in chat.seen] == [False]
    assert [_is_correction_prompt(m) for m in haiku.seen] == [True]
    assert "conversation task" in caplog.text


async def test_a_dangling_corrections_task_follows_the_conversation(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
) -> None:
    """Corrections' provider was removed by hand: the task falls back to "Same as conversation"
    at load, so the conversation's model corrects too, and its failures are not reported on
    their own."""
    sonnet, haiku = _sonnet_and_haiku(saved_llm, models)
    sonnet.correction_error = _rejected()
    saved_llm.saved = SavedLlmSettings(
        providers=(WORK,),
        tasks={
            "conversation": TaskAssignment("work", "sonnet"),
            "corrections": TaskAssignment("gone", "haiku"),
        },
    )

    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    assert sorted(_is_correction_prompt(m) for m in sonnet.seen) == [False, True]
    assert haiku.seen == []
    assert _of(ErrorEvent, events) == []


@pytest.mark.parametrize("explicit", [False, True], ids=["barge-in", "input.interrupt"])
async def test_an_interrupted_reply_keeps_its_correction_on_its_own_model(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
    explicit: bool,
) -> None:
    """Interrupting the reply on "sonnet" does not cancel the correction on "haiku", which
    arrives after the interruption."""
    sonnet, haiku = _sonnet_and_haiku(saved_llm, models)
    sonnet.hold = asyncio.Event()
    haiku.hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    if explicit:
        await session.handle(InputInterrupt())
    else:
        await session.handle(InputText(text="Wait, I have went twice"))
    await _settle()
    assert _of(AssistantTextDone, events)[0] == AssistantTextDone(
        turn_id="t1", text="Sonnet", interrupted=True
    )
    assert _of(Correction, events) == []  # still waiting on haiku

    haiku.hold.set()
    sonnet.hold.set()
    await _settle()

    turns = ["t1"] if explicit else ["t1", "t2"]
    assert sorted(c.turn_id for c in _of(Correction, events)) == turns
    assert all(c.corrected == "I went to the beach yesterday" for c in _of(Correction, events))
    assert [_is_correction_prompt(m) for m in haiku.seen] == [True] * len(turns)
    assert not any(_is_correction_prompt(m) for m in sonnet.seen)


@pytest.mark.parametrize("send_yields", [False, True])
async def test_corrections_failed_after_barge_in_is_sent_once(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
) -> None:
    """Both replies are interrupted (a new message, then `input.interrupt`) before either
    correction fails: the failure is still reported, once, after the interruptions."""
    sonnet, grader = _failing_corrections(saved_llm, models)
    sonnet.hold = asyncio.Event()
    grader.hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()
    await session.handle(InputText(text="Wait, I have went twice"))
    await _settle()
    await session.handle(InputInterrupt())
    await _settle()

    grader.hold.set()
    await _settle()

    done = _of(AssistantTextDone, events)
    assert [(d.turn_id, d.interrupted) for d in done] == [("t1", True), ("t2", True)]
    assert _of(ErrorEvent, events) == [CORRECTIONS_FAILED]
    assert events.index(CORRECTIONS_FAILED) > events.index(done[-1])


async def test_no_corrections_failed_once_the_session_ends(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
) -> None:
    """Ending the session cancels the correction in flight: its failure is never sent."""
    _, grader = _failing_corrections(saved_llm, models)
    grader.hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    assert await session.handle(SessionEnd()) is False
    grader.hold.set()
    await _settle()

    assert _of(ErrorEvent, events) == []


async def test_settings_saved_mid_session_apply_from_the_next_one(
    session: ConversationSession,
    llm: LlmService,
    learner_service: LearnerService,
    speech: SpeechService,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    events: list[ServerEvent],
) -> None:
    """The learner moves both tasks to "opus" in Settings while practising: this conversation
    keeps "sonnet" and "haiku", and the next one starts on "opus"."""
    _, haiku = _sonnet_and_haiku(saved_llm, models)
    opus = ScriptedChat(reply=("Opus", " replies."), correction=CORRECTION)
    models["opus"] = opus
    await session.handle(SessionStart())

    await llm.assign_task("conversation", TaskInput(provider_id="work", model="opus"))
    await llm.assign_task("corrections", TaskInput(same_as_conversation=True))
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    assert [d.text for d in _of(AssistantTextDone, events)] == ["Sonnet replies."]
    assert [c.corrected for c in _of(Correction, events)] == ["I went to the beach yesterday"]
    assert [_is_correction_prompt(m) for m in haiku.seen] == [True]
    assert opus.seen == []

    later: list[ServerEvent] = []
    following = _another_session(llm, learner_service, speech, later)
    await following.handle(SessionStart())
    await following.handle(InputText(text="I have went to the beach"))
    await _settle()

    assert later[0] == SessionReady(level="B1", provider="Anthropic at work", model="opus")
    assert [d.text for d in _of(AssistantTextDone, later)] == ["Opus replies."]
    assert [c.corrected for c in _of(Correction, later)] == ["I went to the beach"]
    assert sorted(_is_correction_prompt(m) for m in opus.seen) == [False, True]
    assert [_is_correction_prompt(m) for m in haiku.seen] == [True]  # not asked again


@pytest.mark.parametrize(
    "starts_apart",
    [
        pytest.param(True, id="moved-to-same-as-conversation"),
        pytest.param(False, id="moved-to-a-failing-provider"),
    ],
)
async def test_whether_corrections_failures_are_reported_is_settled_at_start(
    session: ConversationSession,
    llm: LlmService,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    chat: ScriptedChat,
    events: list[ServerEvent],
    starts_apart: bool,
) -> None:
    """A Corrections change saved mid-session changes neither the running session's model nor
    whether its failures are reported."""
    if starts_apart:
        _, grader = _failing_corrections(saved_llm, models)
    else:  # nothing saved: both tasks on the environment's model
        grader = ScriptedChat(reply_error=_rejected(), correction_error=_rejected())
        models["gpt-5-mini"] = grader
    await session.handle(SessionStart())

    if starts_apart:
        await llm.assign_task("corrections", TaskInput(same_as_conversation=True))
    else:
        await llm.add_provider(
            ProviderCreate(
                name="OpenAI",
                kind="openai",
                base_url="https://api.openai.com/v1",
                api_key=GRADER_KEY,
            )
        )
        [added] = [p for p in (await llm.view()).providers if p.name == "OpenAI"]
        await llm.assign_task("corrections", TaskInput(provider_id=added.id, model="gpt-5-mini"))
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    if starts_apart:
        assert _of(ErrorEvent, events) == [CORRECTIONS_FAILED]
        assert [_is_correction_prompt(m) for m in grader.seen] == [True]
    else:
        assert _of(ErrorEvent, events) == []
        assert grader.seen == []
        assert [c.corrected for c in _of(Correction, events)] == ["I went to the beach"]
        assert sorted(_is_correction_prompt(m) for m in chat.seen) == [False, True]


# ---------------------------------------------------------------- the learning folder

NOTHING_TO_FIX = json.dumps({"corrected": "I like the sea", "items": []})
REPLY = "Nice! What did you do?"


async def test_close_saves_turns_replies_and_corrections(
    session: ConversationSession, chat: ScriptedChat, notebook: FakeNotebook
) -> None:
    """Two typed turns, both answered; only the first needs a correction. A correction with no
    items is "nothing to fix", and the turn keeps none."""
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()
    chat.correction = NOTHING_TO_FIX
    await session.handle(InputText(text="I like the sea"))
    await _settle()

    await session.close()

    [record] = notebook.saved
    assert notebook.turns() == (
        Turn(
            turn_id="t1",
            source="text",
            learner="I have went to the beach",
            tutor=REPLY,
            correction=NoteCorrection("I went to the beach", (ITEM,)),
        ),
        Turn(turn_id="t2", source="text", learner="I like the sea", tutor=REPLY),
    )
    assert record.turns == notebook.turns()
    assert record.started == STARTED
    assert record.level == "B1"
    assert record.conversation_model == "Ollama Cloud (environment) · gpt-oss:120b"


async def test_the_record_names_the_level_and_the_conversation_model(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    learner_service: LearnerService,
    notebook: FakeNotebook,
) -> None:
    """The saved level, and the conversation's provider and model (not the corrections')."""
    _sonnet_and_haiku(saved_llm, models)
    await learner_service.save(LearnerProfile(level="A2", explanations="english"))
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    await session.close()

    [record] = notebook.saved
    assert (record.level, record.conversation_model) == ("A2", "Anthropic at work · sonnet")
    assert notebook.turns()[0].tutor == "Sonnet replies."


async def test_a_spoken_turn_is_recorded_as_voice(
    session: ConversationSession, notebook: FakeNotebook
) -> None:
    await session.handle(SessionStart())
    await _say(session)
    await _settle()

    await session.close()

    [turn] = notebook.turns()
    assert (turn.turn_id, turn.source, turn.learner) == ("t1", "voice", "I have went to the beach")
    assert turn.tutor == REPLY
    assert turn.correction == NoteCorrection("I went to the beach", (ITEM,))


async def test_interrupted_replies_are_recorded_as_interrupted(
    session: ConversationSession, chat: ScriptedChat, notebook: FakeNotebook
) -> None:
    """A reply cut by the next message, one that finishes, and one cut by the close: each keeps
    what was written, and whether it was interrupted."""
    chat.hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()
    await session.handle(InputText(text="Wait, one more thing"))  # barge-in
    chat.hold.set()
    await _settle()
    chat.hold = asyncio.Event()
    await session.handle(InputText(text="And another"))
    await _settle()

    await session.close()  # stops the third reply after "Nice"

    assert [(t.turn_id, t.tutor, t.interrupted) for t in notebook.turns()] == [
        ("t1", "Nice", True),
        ("t2", REPLY, False),
        ("t3", "Nice", True),
    ]


@pytest.mark.parametrize("reply", ["failed", "empty"])
async def test_a_turn_without_a_reply_keeps_no_tutor_text(
    session: ConversationSession, chat: ScriptedChat, notebook: FakeNotebook, reply: str
) -> None:
    if reply == "failed":
        chat.reply_error = ProviderError("auth", "nope")
    else:
        chat.reply = ()
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()

    await session.close()

    [turn] = notebook.turns()
    assert (turn.learner, turn.tutor, turn.interrupted) == ("I have went to the beach", "", False)
    assert turn.correction is not None  # the correction still ran


@pytest.mark.parametrize(
    ("grace_s", "kept"),
    [
        pytest.param(10.0, True, id="answers-within-the-grace"),
        pytest.param(0.1, False, id="slower-than-the-grace"),
    ],
)
async def test_close_waits_for_correction_in_flight(
    session: ConversationSession,
    chat: ScriptedChat,
    notebook: FakeNotebook,
    events: list[ServerEvent],
    monkeypatch: pytest.MonkeyPatch,
    grace_s: float,
    kept: bool,
) -> None:
    """The corrections model answers 0.2 s after `close()` is called. Within the grace, the note
    has the correction, and closing does not sit out the rest of the grace; past it, the
    correction is cancelled and the note has none."""
    monkeypatch.setattr(realtime_session, "CLOSE_GRACE_S", grace_s)
    chat.correction_hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()
    assert [d.text for d in _of(AssistantTextDone, events)] == [REPLY]
    assert _of(Correction, events) == []  # still waiting on the model

    loop = asyncio.get_running_loop()
    answer = loop.call_later(0.2, chat.correction_hold.set)
    began = loop.time()
    await session.close()
    took = loop.time() - began
    answer.cancel()

    [turn] = notebook.turns()
    assert turn.tutor == REPLY
    if kept:
        assert turn.correction == NoteCorrection("I went to the beach", (ITEM,))
        assert chat.corrections_cancelled == 0
        assert took < 5
    else:
        assert turn.correction is None
        assert chat.corrections_cancelled == 1


@pytest.mark.parametrize("ending", ["session.end-then-close", "two-closes-at-once"])
async def test_close_twice_saves_once(
    session: ConversationSession, notebook: FakeNotebook, ending: str
) -> None:
    """Review Focus 1: `handle(SessionEnd())` closes the session, then the WebSocket route's
    `finally` calls `close()` again. One note, and the gate is released once."""
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()

    if ending == "session.end-then-close":
        assert await session.handle(SessionEnd()) is False
        await session.close()
    else:
        await asyncio.gather(session.close(), session.close())

    assert notebook.calls.count("save") == 1
    assert notebook.closed == ["environment"]
    assert [t.learner for t in notebook.turns()] == ["Hello"]


async def test_no_reply_after_close(
    session: ConversationSession,
    chat: ScriptedChat,
    stt: FakeStt,
    notebook: FakeNotebook,
    events: list[ServerEvent],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Review Focus 2: a spoken turn is still being transcribed when the socket closes, and the
    transcription finishes during the grace. No reply or correction starts, nothing is sent,
    nothing raises, and the note does not hold the turn: it never reached the conversation."""
    monkeypatch.setattr(realtime_session, "CLOSE_GRACE_S", 10.0)
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()
    stt.hold = asyncio.Event()
    await _say(session)
    await _settle()  # the transcription waits on the server
    sent, asked = len(events), len(chat.seen)

    loop = asyncio.get_running_loop()
    began = loop.time()
    closing = asyncio.create_task(session.close())
    await _settle()
    stt.hold.set()  # transcribed during the grace
    await closing
    took = loop.time() - began
    await _settle()

    assert events[sent:] == []
    assert len(chat.seen) == asked
    assert [t.learner for t in notebook.turns()] == ["Hello"]
    assert notebook.closed == ["environment"]
    assert took < 5  # the grace ends with the transcription


async def test_memory_reaches_the_prompt(
    session: ConversationSession, chat: ScriptedChat, notebook: FakeNotebook
) -> None:
    notebook.remembered = "M"
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()

    first = next(m for m in chat.seen if not _is_correction_prompt(m))
    assert first[0].role == "system"
    assert first[0].content.endswith("\n\nM")


MEMORY = "What you know about the learner:\n- Goal: use phrasal verbs at work."


async def test_memory_is_read_once_and_stays_out_of_corrections(
    session: ConversationSession, chat: ScriptedChat, notebook: FakeNotebook
) -> None:
    """Read once at the start, the system prompt stays fixed for the whole conversation; the
    corrections prompt does not change."""
    notebook.remembered = MEMORY
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()
    notebook.remembered = "Something the folder learned meanwhile."
    await session.handle(InputText(text="I like the sea"))
    await _settle()

    replies = [m for m in chat.seen if not _is_correction_prompt(m)]
    corrections = [m for m in chat.seen if _is_correction_prompt(m)]
    assert [r[0].content.endswith(f"\n\n{MEMORY}") for r in replies] == [True, True]
    assert len(corrections) == 2
    assert not any("phrasal verbs" in m[0].content for m in corrections)
    assert notebook.calls.count("memory") == 1


async def test_a_hung_folder_does_not_hold_up_the_start(
    session: ConversationSession,
    chat: ScriptedChat,
    notebook: FakeNotebook,
    events: list[ServerEvent],
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    """The memory is read before `session.ready`, and a folder on a drive that hangs (a network
    share gone away) never answers. Past `MEMORY_TIMEOUT_S` the read is given up and the tutor
    starts without memory, well before the UI gives up waiting for `session.ready` (30 s). The
    rest of the conversation is unchanged: the provider is held, and the note is saved."""
    monkeypatch.setattr(realtime_session, "MEMORY_TIMEOUT_S", 0.05)
    notebook.remembered = MEMORY
    notebook.memory_hold = asyncio.Event()  # never set
    caplog.set_level(logging.WARNING, logger="vt_api.realtime.session")

    loop = asyncio.get_running_loop()
    began = loop.time()
    await asyncio.wait_for(session.handle(SessionStart()), 5)  # fails instead of hanging
    took = loop.time() - began
    await session.handle(InputText(text="Hello"))
    await _settle()
    await session.close()

    assert isinstance(events[0], SessionReady)
    assert took < 1
    assert notebook.memory_cancelled == 1  # given up, not left running
    [reply] = [m for m in chat.seen if not _is_correction_prompt(m)]
    assert "phrasal verbs" not in reply[0].content
    assert [r.getMessage() for r in _session_warnings(caplog)] == [
        "The learning folder's memory took too long: the tutor starts without"
    ]
    assert (notebook.opened, notebook.closed) == (["environment"], ["environment"])
    assert [t.learner for t in notebook.turns()] == ["Hello"]


async def test_a_slow_folder_within_the_timeout_is_waited_for(
    session: ConversationSession,
    chat: ScriptedChat,
    notebook: FakeNotebook,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A folder that answers late, but within `MEMORY_TIMEOUT_S`, still reaches the prompt."""
    monkeypatch.setattr(realtime_session, "MEMORY_TIMEOUT_S", 10.0)
    notebook.remembered = MEMORY
    notebook.memory_hold = asyncio.Event()
    asyncio.get_running_loop().call_later(0.05, notebook.memory_hold.set)

    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()

    [reply] = [m for m in chat.seen if not _is_correction_prompt(m)]
    assert reply[0].content.endswith(f"\n\n{MEMORY}")
    assert notebook.memory_cancelled == 0


def test_the_memory_timeout_is_five_seconds() -> None:
    """Well under the UI's 30 s wait for `session.ready`."""
    assert realtime_session.MEMORY_TIMEOUT_S == 5.0


@pytest.mark.parametrize("save_fails", [False, True], ids=["saved", "save-raises"])
async def test_gate_opened_and_closed_with_conversation_provider(
    session: ConversationSession, notebook: FakeNotebook, save_fails: bool
) -> None:
    """The worker gives way while the conversation is open: the gate opens on start and closes
    on close, even when saving the note raises."""
    if save_fails:
        notebook.save_error = RuntimeError("the disk is gone")
    await session.handle(SessionStart())
    assert (notebook.opened, notebook.closed) == ([ENVIRONMENT_PROVIDER_ID], [])
    assert ENVIRONMENT_PROVIDER_ID == "environment"
    await session.handle(InputText(text="Hello"))
    await _settle()

    with suppress(RuntimeError):  # whether `close()` passes the error on is not the point
        await session.close()

    assert notebook.opened == ["environment"]
    assert notebook.closed == ["environment"]
    assert notebook.calls.index("closed:environment") > notebook.calls.index("save")


@pytest.mark.parametrize(
    ("corrections_on", "held"),
    [
        pytest.param("grader", ["grader", "work"], id="corrections-on-their-own-provider"),
        pytest.param("work", ["work"], id="both-on-one-provider"),
    ],
)
async def test_the_gate_holds_the_conversations_and_the_corrections_providers(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    notebook: FakeNotebook,
    corrections_on: str,
    held: list[str],
) -> None:
    """Corrections run alongside every reply, so the note-taker must not take their provider
    either while a conversation is open (a local server serving both would answer the learner
    late). Conversation on Anthropic at work; Corrections on their own OpenAI provider, or on
    the same one. Each provider is opened once and closed once: one entry when both tasks
    resolve to the same provider."""
    if corrections_on == "grader":
        _failing_corrections(saved_llm, models)
    else:
        _sonnet_and_haiku(saved_llm, models)
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()

    await session.close()

    assert sorted(notebook.opened) == held
    assert sorted(notebook.closed) == held


@pytest.mark.parametrize("ending", ["close", "session.end"])
async def test_session_without_start_saves_nothing(
    session: ConversationSession, notebook: FakeNotebook, ending: str
) -> None:
    if ending == "close":
        await session.close()
    else:
        assert await session.handle(SessionEnd()) is False
        await session.close()

    assert notebook.calls == []


@pytest.mark.parametrize("settings_moved", [False, True], ids=["same-settings", "moved-to-work"])
async def test_a_second_start_keeps_the_first_record_and_gate(
    session: ConversationSession,
    saved_llm: SavedLlm,
    models: dict[str, ScriptedChat],
    notebook: FakeNotebook,
    settings_moved: bool,
) -> None:
    """A second `session.start` opens nothing new: one note holds every turn, and the gate the
    first start opened is the one closed, even if the conversation's provider changed in
    Settings in between."""
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()
    if settings_moved:
        _sonnet_and_haiku(saved_llm, models)
    await session.handle(SessionStart())
    await session.handle(InputText(text="I like the sea"))
    await _settle()

    await session.close()

    assert notebook.opened == ["environment"]
    assert notebook.closed == ["environment"]
    [record] = notebook.saved
    assert record.started == STARTED
    assert [(t.turn_id, t.learner) for t in notebook.turns()] == [
        ("t1", "Hello"),
        ("t2", "I like the sea"),
    ]


def test_the_close_grace_is_ten_seconds() -> None:
    assert realtime_session.CLOSE_GRACE_S == 10.0


# ---------------------------------------------------------------- the learning folder: closing


@dataclass
class FakeSocket:
    """The WebSocket under a session, as `ws.py`'s `send` sees it. Once `gone`, every send
    raises what Starlette raises for a client that went away. `hold` makes the next send of an
    event of that kind wait for `release`: the frame is on its way when something else
    happens."""

    events: list[ServerEvent] = field(default_factory=list)
    gone: bool = False
    hold: type[object] | None = None
    held: asyncio.Event = field(default_factory=asyncio.Event)
    """Set once a send waits on `release`."""
    release: asyncio.Event = field(default_factory=asyncio.Event)

    async def send(self, event: ServerEvent) -> None:
        if self.hold is not None and isinstance(event, self.hold):
            self.hold = None
            self.held.set()
            await self.release.wait()
        if self.gone:
            raise WebSocketDisconnect(code=1006)
        self.events.append(event)

    async def send_audio(self, pcm: bytes) -> None:
        if self.gone:
            raise WebSocketDisconnect(code=1006)


@pytest.fixture
def ws() -> FakeSocket:
    return FakeSocket()


@pytest.fixture
def on_socket(
    llm: LlmService,
    learner_service: LearnerService,
    speech: SpeechService,
    notebook: FakeNotebook,
    ws: FakeSocket,
    short_grace: float,
) -> ConversationSession:
    """A session over `ws`, a socket that can go away or stall."""
    ticks = itertools.count()
    return ConversationSession(
        send=ws.send,
        send_audio=ws.send_audio,
        llm=llm,
        learner=learner_service,
        speech=speech,
        notebook=cast(NotebookService, notebook),
        clock=lambda: next(ticks) / 10,
        now=lambda: STARTED,
    )


async def test_a_close_cancelled_during_the_grace_still_saves_the_note(
    session: ConversationSession,
    chat: ScriptedChat,
    notebook: FakeNotebook,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Anti-goal: a conversation that ended is lost. At shutdown the server can cancel the
    WebSocket's task while `close()` waits for a correction (uvicorn's graceful timeout, a second
    Ctrl+C, a test client leaving). The note is still saved with what the conversation has, the
    provider is released, the correction stops, and the cancellation still goes through."""
    monkeypatch.setattr(realtime_session, "CLOSE_GRACE_S", 10.0)
    chat.correction_hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()
    closing = asyncio.create_task(session.close())
    await _settle()
    assert "save" not in notebook.calls  # waiting for the correction

    closing.cancel()
    with suppress(asyncio.CancelledError):
        await closing

    assert closing.cancelled()
    assert notebook.calls.count("save") == 1, "the conversation was lost"
    [turn] = notebook.turns()
    assert (turn.learner, turn.tutor, turn.correction) == ("I have went to the beach", REPLY, None)
    assert notebook.closed == ["environment"]
    assert chat.corrections_cancelled == 1  # nothing left running

    await session.close()  # the route's `finally`, when it still runs
    assert (notebook.calls.count("save"), notebook.closed) == (1, ["environment"])


async def test_a_close_cancelled_while_saving_still_writes_the_note(
    session: ConversationSession, notebook: FakeNotebook
) -> None:
    """The same cancellation while the note is being written (a slow folder, or another
    conversation saving first): the write finishes on its own, and the provider is released."""
    notebook.save_hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()
    closing = asyncio.create_task(session.close())
    await _settle()
    assert notebook.calls[-1] == "save"  # writing

    closing.cancel()
    with suppress(asyncio.CancelledError):
        await closing
    notebook.save_hold.set()
    await _settle()

    assert notebook.written == 1, "the note's write was cancelled half-way"
    assert notebook.closed == ["environment"]


async def test_a_turn_already_starting_when_the_session_closes_gets_no_reply(
    on_socket: ConversationSession,
    ws: FakeSocket,
    chat: ScriptedChat,
    notebook: FakeNotebook,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Review Focus 2, one step later: the transcription has finished and the turn's
    `transcript.final` is on its way when the conversation closes. No reply or correction starts
    after `close()`, and nothing is recorded after the note is saved."""
    monkeypatch.setattr(realtime_session, "CLOSE_GRACE_S", 10.0)
    session = on_socket
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()
    ws.hold = TranscriptFinal
    await _say(session)
    await asyncio.wait_for(ws.held.wait(), 1)  # t2's transcript.final is being sent
    asked = len(chat.seen)

    closing = asyncio.create_task(session.close())
    await _settle()
    sent = len(ws.events)
    ws.release.set()
    await closing
    await _settle()

    assert len(chat.seen) == asked, "the model was asked for a reply or a correction"
    assert _of(AssistantTextDelta, ws.events[sent:]) == []
    assert _of(AssistantTextDone, ws.events[sent:]) == []
    [record] = notebook.saved
    assert record.turns == notebook.turns()  # nothing recorded after the save
    assert notebook.closed == ["environment"]


@pytest.mark.parametrize("heard", ["nothing", "an-error"])
async def test_a_transcription_ending_in_the_grace_sends_nothing(
    session: ConversationSession,
    chat: ScriptedChat,
    stt: FakeStt,
    events: list[ServerEvent],
    monkeypatch: pytest.MonkeyPatch,
    heard: str,
) -> None:
    """Review Focus 2's other endings: a transcription that hears nothing, or fails, while the
    conversation closes (a correction still running) has no one to tell. The socket is closing or
    gone, and a send to a dead socket fails in a task nobody awaits."""
    monkeypatch.setattr(realtime_session, "CLOSE_GRACE_S", 10.0)
    chat.correction_hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()
    stt.hold = asyncio.Event()
    if heard == "nothing":
        stt.text = ""
    else:
        stt.error = ProviderError("unavailable", "The speech server is restarting.")
    await _say(session)
    await _settle()
    sent = len(events)

    closing = asyncio.create_task(session.close())
    await _settle()
    stt.hold.set()  # during the grace
    await _settle()
    chat.correction_hold.set()
    await closing

    assert _of(ErrorEvent, events[sent:]) == []


async def test_close_does_not_wait_for_a_transcription_it_would_drop(
    session: ConversationSession,
    stt: FakeStt,
    notebook: FakeNotebook,
    events: list[ServerEvent],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The spec's grace is for corrections ("wait ≤ 10 s for corrections in flight"). A
    transcription still running when the conversation closes is dropped whatever it hears
    (Review Focus 2), so waiting for it only delays the note, the provider's release and a
    shutdown (Docker's stop timeout is also 10 s)."""
    monkeypatch.setattr(realtime_session, "CLOSE_GRACE_S", 1.0)
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()
    stt.hold = asyncio.Event()  # the speech server does not answer
    await _say(session)
    await _settle()
    sent = len(events)

    loop = asyncio.get_running_loop()
    began = loop.time()
    await session.close()
    took = loop.time() - began
    stt.hold.set()
    await _settle()

    assert took < 0.5
    assert events[sent:] == []
    assert [t.learner for t in notebook.turns()] == ["Hello"]


async def test_a_correction_landing_in_the_grace_is_kept_when_the_socket_is_gone(
    on_socket: ConversationSession,
    ws: FakeSocket,
    chat: ScriptedChat,
    notebook: FakeNotebook,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The learner closed the window: the correction still running is recorded although sending
    it fails, and closing does not raise."""
    monkeypatch.setattr(realtime_session, "CLOSE_GRACE_S", 10.0)
    chat.correction_hold = asyncio.Event()
    session = on_socket
    await session.handle(SessionStart())
    await session.handle(InputText(text="I have went to the beach"))
    await _settle()
    ws.gone = True

    closing = asyncio.create_task(session.close())
    await _settle()
    chat.correction_hold.set()
    await closing

    [turn] = notebook.turns()
    assert turn.correction == NoteCorrection("I went to the beach", (ITEM,))
    assert _of(Correction, ws.events) == []
    assert notebook.closed == ["environment"]


async def test_a_reply_cut_by_the_socket_going_away_keeps_what_was_written(
    on_socket: ConversationSession, ws: FakeSocket, chat: ScriptedChat, notebook: FakeNotebook
) -> None:
    """The learner closes the window while the tutor answers, and the reply's next frame fails to
    send before `close()` runs. What the tutor wrote so far is in the note, marked as
    interrupted, as when `close()` interrupts it first."""
    chat.hold = asyncio.Event()
    session = on_socket
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()  # "Nice" was sent; the rest is still being written
    ws.gone = True
    chat.hold.set()
    await _settle()

    await session.close()

    [turn] = notebook.turns()
    assert turn.tutor.startswith("Nice"), "the tutor's last reply was lost"
    assert turn.interrupted


async def test_the_gate_is_released_when_the_socket_dies_as_the_session_starts(
    on_socket: ConversationSession, ws: FakeSocket, notebook: FakeNotebook
) -> None:
    """`session.ready` fails to send: the start raises out of the route, whose `finally` closes
    the session, and the provider opened for it is released."""
    ws.gone = True
    with pytest.raises(WebSocketDisconnect):
        await on_socket.handle(SessionStart())

    await on_socket.close()

    assert (notebook.opened, notebook.closed) == (["environment"], ["environment"])


async def test_a_conversation_with_no_turns_releases_the_gate(
    session: ConversationSession, notebook: FakeNotebook
) -> None:
    await session.handle(SessionStart())

    await session.close()

    assert (notebook.opened, notebook.closed) == (["environment"], ["environment"])
    assert all(not record.turns for record in notebook.saved)


async def test_turns_are_recorded_in_the_order_they_reach_the_conversation(
    session: ConversationSession, stt: FakeStt, notebook: FakeNotebook
) -> None:
    """A spoken turn still being transcribed when the learner types: the typed one is t1 and the
    spoken one t2, and the note follows that order, as the history and the turn ids do."""
    stt.hold = asyncio.Event()
    await session.handle(SessionStart())
    await _say(session)
    await _settle()
    await session.handle(InputText(text="I like the sea"))
    await _settle()
    stt.hold.set()
    await _settle()

    await session.close()

    assert [(t.turn_id, t.source, t.learner, t.tutor) for t in notebook.turns()] == [
        ("t1", "text", "I like the sea", REPLY),
        ("t2", "voice", "I have went to the beach", REPLY),
    ]


async def test_a_reply_whose_voice_is_cut_is_recorded_once_and_whole(
    session: ConversationSession, chat: ScriptedChat, tts: FakeTts, notebook: FakeNotebook
) -> None:
    """The reply's text is complete when the learner speaks over its voice: the note and the
    history hold it once, whole and not interrupted."""
    tts.hold = asyncio.Event()  # each reply's voice stalls on its second sentence
    await session.handle(SessionStart(speak=True))
    await session.handle(InputText(text="Hello"))
    await _settle()
    await session.handle(InputText(text="Again"))
    await _settle()

    await session.close()

    assert [(t.learner, t.tutor, t.interrupted) for t in notebook.turns()] == [
        ("Hello", REPLY, False),
        ("Again", REPLY, False),
    ]
    replies = [m for m in chat.seen if not _is_correction_prompt(m)]
    assert [m.content for m in replies[-1][1:]] == ["Hello", REPLY, "Again"]


@pytest.mark.parametrize("send_yields", [True])
async def test_two_turns_landing_together_leave_no_reply_running_after_close(
    session: ConversationSession,
    chat: ScriptedChat,
    stt: FakeStt,
    notebook: FakeNotebook,
    events: list[ServerEvent],
) -> None:
    """Two spoken turns whose transcriptions finish together, on a socket that lets other tasks
    run while it sends. The second turn interrupts the first one's reply, so when the
    conversation closes no reply is left running: nothing is sent after `close()`, and nothing
    is recorded after the note is saved."""
    chat.hold = asyncio.Event()  # replies (and corrections) wait after their first chunk
    stt.hold = asyncio.Event()
    await session.handle(SessionStart())
    await _say(session)
    await _say(session)
    await _settle()
    stt.hold.set()  # both transcriptions finish together
    await _settle()
    assert [t.turn_id for t in _of(TranscriptFinal, events)] == ["t1", "t2"]

    await session.close()
    sent = len(events)
    chat.hold.set()
    await _settle()

    assert events[sent:] == []
    [record] = notebook.saved
    assert record.turns == notebook.turns()


# ---------------------------------------------------------------- closing: audit


@pytest.mark.parametrize("heard", ["a-turn", "nothing", "an-error"])
async def test_a_transcription_back_while_close_stops_the_reply_is_dropped(
    session: ConversationSession,
    chat: ScriptedChat,
    stt: FakeStt,
    notebook: FakeNotebook,
    events: list[ServerEvent],
    heard: str,
) -> None:
    """Review Focus 2, while the tutor is still answering: the learner speaks over the reply and
    leaves at once. The transcription comes back while `close()` waits for the reply to stop,
    so it is not cancelled: whatever it heard (a turn, nothing, or an error) is dropped. No
    frame is sent for it, no reply or correction starts, and the note keeps only the turn that
    reached the conversation."""
    chat.hold = asyncio.Event()  # the reply stops after "Nice"; its correction waits too
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()
    stt.hold = asyncio.Event()
    if heard == "nothing":
        stt.text = ""
    elif heard == "an-error":
        stt.error = ProviderError("unavailable", "The speech server is restarting.")
    await _say(session)
    await _settle()  # being transcribed
    sent, asked = len(events), len(chat.seen)

    stt.hold.set()  # the transcription answers...
    await session.close()  # ...while close() stops the reply
    await _settle()

    assert stt.answered == 1, "the transcription was cancelled, not dropped"
    [done] = events[sent:]  # the interrupted reply's own end, nothing for the transcription
    assert isinstance(done, AssistantTextDone)
    assert (done.turn_id, done.interrupted) == ("t1", True)
    assert len(chat.seen) == asked
    assert [(t.turn_id, t.learner, t.tutor, t.interrupted) for t in notebook.turns()] == [
        ("t1", "Hello", "Nice", True)
    ]
    assert notebook.closed == ["environment"]


async def test_a_message_after_close_is_ignored(
    session: ConversationSession,
    chat: ScriptedChat,
    notebook: FakeNotebook,
    events: list[ServerEvent],
) -> None:
    """Once closed, the conversation is over: a late message sends nothing, asks no model, and
    is not added to the note already saved."""
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()
    await session.close()
    sent, asked = len(events), len(chat.seen)

    await session.handle(InputText(text="One more thing"))
    await session.learner_said("And a spoken one", "voice", stt_ms=100)
    await _settle()

    assert events[sent:] == []
    assert len(chat.seen) == asked
    [record] = notebook.saved
    assert [t.learner for t in record.turns] == ["Hello"]


async def test_a_turn_announced_while_close_stops_another_reply_gets_none(
    on_socket: ConversationSession, ws: FakeSocket, chat: ScriptedChat, notebook: FakeNotebook
) -> None:
    """Review Focus 2, one step later: a spoken turn's `transcript.final` is on its way while
    the learner types another message, whose reply starts; then they leave. The spoken turn's
    frame goes out while `close()` stops the typed turn's reply, so the spoken turn reached the
    conversation (it is in the note), but nothing starts for it: no reply, no correction."""
    session = on_socket
    chat.hold = asyncio.Event()  # replies stop after "Nice"; corrections wait
    await session.handle(SessionStart())
    ws.hold = TranscriptFinal
    await _say(session)
    await asyncio.wait_for(ws.held.wait(), 1)  # t1's transcript.final is being sent
    await session.handle(InputText(text="I like the sea"))  # t2: its reply starts
    await _settle()
    asked = len(chat.seen)  # t2's reply and correction

    ws.release.set()  # t1's frame goes out...
    await session.close()  # ...while close() stops t2's reply
    await _settle()

    assert len(chat.seen) == asked, "t1 got a reply or a correction after close"
    assert [e.turn_id for e in _of(TranscriptFinal, ws.events)] == ["t2", "t1"]
    assert {e.turn_id for e in _of(AssistantTextDelta, ws.events)} == {"t2"}
    assert [(t.turn_id, t.source, t.tutor, t.interrupted) for t in notebook.turns()] == [
        ("t1", "voice", "", False),
        ("t2", "text", "Nice", True),
    ]
    assert notebook.closed == ["environment"]


async def test_a_close_cancelled_while_the_reply_reports_its_cut_stops_that_reply(
    on_socket: ConversationSession, ws: FakeSocket, chat: ScriptedChat, notebook: FakeNotebook
) -> None:
    """At shutdown the WebSocket's task can be cancelled while `close()` waits for the reply to
    stop, and the reply is stuck sending its last frame (`assistant.text.done`, interrupted) on
    a congested socket. That reply is stopped too, so nothing is sent once the conversation is
    over; the note keeps what the tutor wrote, the provider is released, and the cancellation
    goes through."""
    session = on_socket
    chat.hold = asyncio.Event()
    await session.handle(SessionStart())
    await session.handle(InputText(text="Hello"))
    await _settle()  # "Nice" was sent; the rest is still being written
    ws.hold = AssistantTextDone
    closing = asyncio.create_task(session.close())
    await asyncio.wait_for(ws.held.wait(), 1)  # the reply's last frame is stuck

    closing.cancel()
    with suppress(asyncio.CancelledError):
        await closing
    ws.release.set()  # the socket frees up
    await _settle()

    assert closing.cancelled()
    assert _of(AssistantTextDone, ws.events) == [], "the reply sent a frame after close"
    [turn] = notebook.turns()
    assert (turn.tutor, turn.interrupted) == ("Nice", True)
    assert notebook.closed == ["environment"]
