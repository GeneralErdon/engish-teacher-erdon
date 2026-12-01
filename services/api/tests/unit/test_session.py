"""The conversation session with scripted chat models and fake speech: no network,
deterministic timing."""

import asyncio
import itertools
import json
import logging
from collections.abc import AsyncIterator, Callable, Sequence
from dataclasses import dataclass, field, replace
from typing import get_args
from unittest.mock import AsyncMock, create_autospec

import pytest
from pydantic import SecretStr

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
from vt_api.domain.speech import (
    EngineUnreachable,
    GpuProblem,
    Recognition,
    SessionSpeech,
    VoiceChoice,
    transcription_timeout_s,
)
from vt_api.ports.llm import ChatModel
from vt_api.realtime.session import ConversationSession
from vt_api.services.learner import LearnerService
from vt_api.services.llm import LlmService
from vt_api.services.speech import SpeechService
from vt_contracts.llm import ENVIRONMENT_PROVIDER_ID, LlmTask, ProviderCreate, TaskInput
from vt_contracts.speech import ModelStatus, SpeechSettings
from vt_contracts.ws import (
    AssistantAudioDone,
    AssistantAudioStarted,
    AssistantTextDelta,
    AssistantTextDone,
    Correction,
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


@dataclass
class ScriptedChat:
    """Replies with `reply`; answers correction prompts with `correction`."""

    reply: Sequence[str] = ("Nice", "! What did you do?")
    correction: str = CORRECTION
    reply_error: ProviderError | None = None
    correction_error: ProviderError | None = None
    hold: asyncio.Event | None = None
    """When set, the reply waits on it after its first chunk (to test interruptions)."""
    seen: list[list[ChatMessage]] = field(default_factory=list)

    async def stream(
        self, messages: Sequence[ChatMessage], *, max_tokens: int | None = None
    ) -> AsyncIterator[str]:
        self.seen.append(list(messages))
        if "corrections as JSON" in messages[0].content:
            if self.hold:
                await self.hold.wait()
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

    async def transcribe(self, wav: bytes, model: str, timeout_s: float) -> str:
        self.heard.append(wav)
        self.asked.append((model, timeout_s))
        if self.hold:
            await self.hold.wait()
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


@pytest.fixture
def session(
    llm: LlmService,
    events: list[ServerEvent],
    audio: list[bytes],
    learner_service: LearnerService,
    speech: SpeechService,
    send_yields: bool,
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
        clock=lambda: next(ticks) / 10,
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
) -> ConversationSession:
    """A second socket on the same services: a reconnect, or another window."""

    async def send(event: ServerEvent) -> None:
        events.append(event)

    async def send_audio(pcm: bytes) -> None:
        pass

    return ConversationSession(
        send=send, send_audio=send_audio, llm=llm, learner=learner_service, speech=speech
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
