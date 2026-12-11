"""Record `session_audio.json`: what the Python api's `ConversationSession` sends while the tutor
speaks, is interrupted or loses its voice, and when the GPU recognition stops answering, for
`services/api/tests/session_audio.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_session_audio.py

The session runs as `tests/unit/test_session.py` runs it, over small in-memory fakes written here
as the Rust test writes its own (`tests/session_support/mod.rs`):
- `Chat`: `ScriptedChat`. Replies stream `reply`; with `hold`, a reply waits after its first chunk
  and a correction before answering, until `release_chat`. With `fail_after`, a reply raises
  `ProviderError("connection", CHAT_FAILURE)` once that many chunks are out. Correction prompts
  are answered with `CORRECTION`.
- `Stt`: Speaches, which hears `STT_TEXT`; after `["stt", "fail"]` it raises
  `ProviderError("connection", STT_FAILURE)`, and after `["stt", "ok"]` it answers again.
- `Gpu`: whisper.cpp, which hears `GPU_TEXT`; with `unreachable` it raises `EngineUnreachable`,
  and with `hold` it waits until `release_gpu`.
- `Tts`: `FakeTts`, which says each word of a sentence as one chunk of "audio" (the word's
  bytes). With `fail_after`, it raises `ProviderError("connection", TTS_FAILURE)` at that word of
  every sentence; with `hold`, it waits after the first word of every sentence until
  `release_tts`.
- the socket's `send` lets other tasks run first (`asyncio.sleep(0)`) when `send_yields` is set.
  After `["gone"]`, every send raises `Gone`, as a socket the client left does; the events it
  refused are kept apart.
- `for_session` answers `SPEECH`, or `ON_THE_GPU` with `on_gpu`, as `test_session.py`'s
  `AsyncMock` did; the Rust test reaches the same choices through the real service's settings.
- the clock ticks 100 ms per read, as in `test_session.py`; the Rust test runs on its own clock,
  so latencies are recorded but not compared.

Each scenario lists its `steps`:
- `["start", speak]`: `session.start`;
- `["update", speak]`: `session.update`;
- `["text", text]`: `input.text`, awaited;
- `["say"]`: half a second of audio in 640-byte frames, then `input.commit`;
- `["interrupt"]`: `input.interrupt`;
- `["stt", "fail" | "ok"]`: Speaches fails from now on, or answers again;
- `["gone"]`: the client goes away: every send fails from now on;
- `["release_chat"]`, `["release_tts"]`, `["release_gpu"]`: that fake's hold is set;
- `["settle"]`: 50 turns of the event loop.

Every scenario ends with a settle and `close()`. The output holds, for each scenario:
- `frames`: everything sent, in order: `{"event": ...}` as `model_dump(mode="json")` writes it,
  or `{"audio": ...}`, the chunk's bytes as text;
- `refused`: the events the session tried to send once the client was gone, in order;
- `said`: the sentences asked of the voice, in order;
- `heard`: each transcription asked of Speaches: its model, the WAV's size and the timeout;
- `gpu_asked`: the model path of each transcription asked of whisper.cpp;
- `turns`: the record's turns as the notebook was given them.
"""

import asyncio
import itertools
import json
from collections.abc import AsyncIterator, Sequence
from dataclasses import dataclass, field, replace
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, cast

from pydantic import SecretStr

from vt_api.domain.llm import ChatMessage, ProviderError, environment_config
from vt_api.domain.notebook.session import SessionRecord
from vt_api.domain.speech import (
    EngineUnreachable,
    Recognition,
    SessionSpeech,
    VoiceChoice,
)
from vt_api.ports.llm import ChatModel
from vt_api.realtime.session import ConversationSession
from vt_api.services.learner import LearnerService
from vt_api.services.llm import LlmService
from vt_api.services.notebook import NotebookService
from vt_api.services.speech import SpeechService
from vt_contracts.learner import LearnerProfile
from vt_contracts.speech import SpeechSettings
from vt_contracts.ws import (
    InputCommit,
    InputInterrupt,
    InputText,
    ServerEvent,
    SessionStart,
    SessionUpdate,
)

OUTPUT = Path(__file__).with_name("session_audio.json")

ENV_MODEL = "gpt-oss:120b"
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
CHAT_FAILURE = "The connection dropped."
STT_TEXT = "I have went to the beach"
GPU_TEXT = "I have gone to the beach"
STT_FAILURE = "Could not connect to http://localhost:8000/v1."
TTS_FAILURE = "Could not connect to http://localhost:8000/v1."
GPU_URL = "http://localhost:8002/v1"
STARTED = datetime(2026, 12, 1, 18, 30, tzinfo=UTC)
DEFAULTS = SpeechSettings(
    stt_model="whisper",
    stt_engine="openai",
    stt_gpu_model="ggerganov/whisper.cpp/ggml-small.en-q8_0.bin",
    tts_model="kokoro",
    tts_voice="af_heart",
    tts_speed=0.95,
    max_turn_s=120,
)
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
HALF_A_SECOND = bytes(16_000)


@dataclass
class Chat:
    reply: Sequence[str] = ("Nice", "! What did you do?")
    fail_after: int | None = None
    hold: asyncio.Event | None = None

    async def stream(
        self, messages: Sequence[ChatMessage], *, max_tokens: int | None = None
    ) -> AsyncIterator[str]:
        if "corrections as JSON" in messages[0].content:
            if self.hold:
                await self.hold.wait()
            yield CORRECTION
            return
        for index, chunk in enumerate(self.reply):
            if index == self.fail_after:
                raise ProviderError("connection", CHAT_FAILURE)
            if index == 1 and self.hold:
                await self.hold.wait()
            yield chunk
        if self.fail_after == len(self.reply):
            raise ProviderError("connection", CHAT_FAILURE)

    async def list_models(self) -> list[str]:
        return []


@dataclass
class Stt:
    failing: bool = False
    heard: list[dict[str, Any]] = field(default_factory=list)

    async def transcribe(self, wav: bytes, model: str, timeout_s: float) -> str:
        self.heard.append({"model": model, "wav_bytes": len(wav), "timeout_s": timeout_s})
        if self.failing:
            raise ProviderError("connection", STT_FAILURE)
        return STT_TEXT


@dataclass
class Gpu:
    unreachable: bool = False
    hold: asyncio.Event | None = None
    asked: list[str] = field(default_factory=list)

    async def transcribe(self, wav: bytes, model: str, timeout_s: float) -> str:
        self.asked.append(model)
        if self.hold:
            await self.hold.wait()
        if self.unreachable:
            raise EngineUnreachable(GPU_URL)
        return GPU_TEXT


@dataclass
class Tts:
    fail_after: int | None = None
    hold: asyncio.Event | None = None
    said: list[str] = field(default_factory=list)

    async def synthesize(self, text: str, voice: VoiceChoice) -> AsyncIterator[bytes]:
        self.said.append(text)
        for index, word in enumerate(text.split()):
            if self.fail_after is not None and index == self.fail_after:
                raise ProviderError("connection", TTS_FAILURE)
            if index == 1 and self.hold:
                await self.hold.wait()
            yield word.encode()


class Gone(Exception):  # noqa: N818 (a condition, named for what happened)
    """The client went away: the socket refuses every send."""


class Saved:
    """A settings store with nothing saved."""

    async def load(self) -> None:
        return None

    async def save(self, value: object) -> None:
        raise NotImplementedError

    async def clear(self) -> None:
        raise NotImplementedError


class Unused:
    """A speech port the scenarios never reach."""

    def __getattr__(self, name: str) -> object:
        raise AssertionError(f"the session used an unused fake: {name}")


@dataclass
class Notebook:
    records: list[SessionRecord] = field(default_factory=list)

    async def memory(self) -> str:
        return ""

    def conversation_opened(self, provider_id: str) -> None:
        pass

    def conversation_closed(self, provider_id: str) -> None:
        pass

    async def save_session(self, record: SessionRecord) -> None:
        self.records.append(record)


async def _settle() -> None:
    for _ in range(50):
        await asyncio.sleep(0)


async def run(scenario: dict[str, Any]) -> dict[str, Any]:
    chat = Chat(**scenario.get("chat", {}))
    if scenario.get("chat_hold"):
        chat.hold = asyncio.Event()
    tts = Tts(fail_after=scenario.get("tts_fail_after"))
    if scenario.get("tts_hold"):
        tts.hold = asyncio.Event()
    gpu = Gpu(unreachable=scenario.get("gpu_unreachable", False))
    if scenario.get("gpu_hold"):
        gpu.hold = asyncio.Event()
    stt = Stt()
    frames: list[dict[str, Any]] = []
    refused: list[dict[str, Any]] = []
    gone = False
    notebook = Notebook()
    send_yields = scenario.get("send_yields", False)
    ticks = itertools.count()

    async def send(event: ServerEvent) -> None:
        if send_yields:
            await asyncio.sleep(0)
        if gone:
            refused.append(event.model_dump(mode="json"))
            raise Gone
        frames.append({"event": event.model_dump(mode="json")})

    async def send_audio(pcm: bytes) -> None:
        if send_yields:
            await asyncio.sleep(0)
        if gone:
            raise Gone
        frames.append({"audio": pcm.decode()})

    llm = LlmService(
        repository=Saved(),
        chat_models=lambda provider: cast(ChatModel, chat),
        environment=environment_config(
            kind="ollama_cloud",
            base_url="https://ollama.com",
            model=ENV_MODEL,
            api_key=SecretStr("fake" * 3 + "env0"),
        ),
    )
    learner = LearnerService(
        repository=Saved(),
        environment=LearnerProfile(level="B1", explanations="native"),
        native_language="es",
    )
    unused = cast(Any, Unused())
    speech = SpeechService(
        repository=Saved(),
        stt=cast(Any, stt),
        tts=cast(Any, tts),
        recognition_server=unused,
        voice_server=unused,
        files=unused,  # the GPU engine is usable only with a models folder
        defaults=DEFAULTS,
        gpu_stt=cast(Any, gpu),
    )
    chosen = ON_THE_GPU if scenario.get("on_gpu") else SPEECH

    async def for_session() -> SessionSpeech:
        return chosen

    speech.for_session = for_session  # type: ignore[method-assign]
    session = ConversationSession(
        send=send,
        send_audio=send_audio,
        llm=llm,
        learner=learner,
        speech=speech,
        notebook=cast(NotebookService, notebook),
        clock=lambda: next(ticks) / 10,
        now=lambda: STARTED,
    )
    for step in scenario["steps"]:
        match step:
            case ["start", speak]:
                await session.handle(SessionStart(speak=speak))
            case ["update", speak]:
                await session.handle(SessionUpdate(speak=speak))
            case ["text", text]:
                await session.handle(InputText(text=text))
            case ["say"]:
                for start in range(0, len(HALF_A_SECOND), 640):
                    session.audio(HALF_A_SECOND[start : start + 640])
                await session.handle(InputCommit())
            case ["interrupt"]:
                await session.handle(InputInterrupt())
            case ["stt", "fail"]:
                stt.failing = True
            case ["stt", "ok"]:
                stt.failing = False
            case ["gone"]:
                gone = True
            case ["release_chat"]:
                assert chat.hold is not None
                chat.hold.set()
            case ["release_tts"]:
                assert tts.hold is not None
                tts.hold.set()
            case ["release_gpu"]:
                assert gpu.hold is not None
                gpu.hold.set()
            case ["settle"]:
                await _settle()
            case _:
                raise AssertionError(f"unknown step {step!r}")
    await _settle()
    await session.close()
    [record] = notebook.records
    return {
        **scenario,
        "frames": frames,
        "refused": refused,
        "said": tts.said,
        "heard": stt.heard,
        "gpu_asked": gpu.asked,
        "turns": [
            {
                "turn_id": turn.turn_id,
                "source": turn.source,
                "learner": turn.learner,
                "tutor": turn.tutor,
                "interrupted": turn.interrupted,
            }
            for turn in record.turns
        ],
    }


SPOKEN_TURN = [["start", True], ["text", "I have went to the beach"], ["settle"]]

SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "a sentence is spoken while the next is written",
        "chat": {"reply": ["Nice! ", "What did you do?"]},
        "chat_hold": True,
        "steps": [*SPOKEN_TURN, ["release_chat"], ["settle"]],
    },
    {
        "name": "two sentences spoken after the text",
        "chat": {"reply": ["Hello there. ", "How are you?"]},
        "steps": SPOKEN_TURN,
    },
    {
        "name": "interrupting stops the voice",
        "tts_hold": True,
        "steps": [*SPOKEN_TURN, ["interrupt"], ["release_tts"], ["settle"]],
    },
    {
        "name": "interrupting while writing stops the voice too",
        "chat": {"reply": ["Nice! ", "What did you do?"]},
        "chat_hold": True,
        "steps": [*SPOKEN_TURN, ["interrupt"], ["release_chat"], ["settle"]],
    },
    {
        "name": "interrupting before the voice starts",
        "chat_hold": True,
        "steps": [*SPOKEN_TURN, ["interrupt"], ["release_chat"], ["settle"]],
    },
    {
        "name": "the voice fails on its first word",
        "chat": {"reply": ["Nice to meet you!"]},
        "tts_fail_after": 0,
        "steps": SPOKEN_TURN,
    },
    {
        "name": "the voice fails on its second word",
        "chat": {"reply": ["Nice to meet you!"]},
        "tts_fail_after": 1,
        "steps": SPOKEN_TURN,
    },
    {
        "name": "the voice fails while the reply is still written",
        "chat": {"reply": ["Nice! ", "What did you do?"]},
        "chat_hold": True,
        "tts_fail_after": 0,
        "steps": [*SPOKEN_TURN, ["release_chat"], ["settle"]],
    },
    {
        "name": "the voice fails on the reply's last sentence",
        "chat": {"reply": ["Hi. ", "What did you do?"]},
        "tts_fail_after": 1,
        "steps": SPOKEN_TURN,
    },
    {
        "name": "a reply that fails once its voice began",
        "chat": {"reply": ["Nice! ", "What did you do?"], "fail_after": 2},
        "chat_hold": True,
        "steps": [*SPOKEN_TURN, ["release_chat"], ["settle"]],
    },
    {
        "name": "the voice fails, then its reply is interrupted",
        "chat": {"reply": ["Hello there. ", "How are you?"]},
        "chat_hold": True,
        "tts_fail_after": 1,
        "steps": [*SPOKEN_TURN, ["interrupt"], ["release_chat"], ["settle"]],
    },
    {
        "name": "the voice fails, then its reply fails",
        "chat": {"reply": ["Hello there. ", "How are you?"], "fail_after": 2},
        "chat_hold": True,
        "tts_fail_after": 1,
        "steps": [*SPOKEN_TURN, ["release_chat"], ["settle"]],
    },
    {
        "name": "the voice fails, then a new message comes",
        "chat": {"reply": ["Hello there. ", "How are you?"]},
        "chat_hold": True,
        "tts_fail_after": 1,
        "steps": [*SPOKEN_TURN, ["text", "Wait"], ["release_chat"], ["settle"]],
    },
    {
        "name": "the client goes away while the tutor speaks and writes",
        "chat": {"reply": ["Hello there friend. ", "How are you?"]},
        "chat_hold": True,
        "tts_hold": True,
        "steps": [
            *SPOKEN_TURN,
            ["gone"],
            ["release_tts"],
            ["settle"],
            ["release_chat"],
            ["settle"],
        ],
    },
    {
        "name": "the client goes away while the tutor speaks the rest",
        "tts_hold": True,
        "steps": [*SPOKEN_TURN, ["gone"], ["release_tts"], ["settle"]],
    },
    {
        "name": "a new message while the tutor speaks",
        "tts_hold": True,
        "steps": [
            *SPOKEN_TURN,
            ["text", "Wait, one more thing"],
            ["settle"],
            ["release_tts"],
            ["settle"],
        ],
    },
    {
        "name": "a new message while the tutor speaks, on a socket that yields",
        "tts_hold": True,
        "send_yields": True,
        "steps": [
            *SPOKEN_TURN,
            ["text", "Wait, one more thing"],
            ["settle"],
            ["release_tts"],
            ["settle"],
        ],
    },
    {
        "name": "the voice switched on, then off",
        "steps": [
            ["start", False],
            ["text", "Hello"],
            ["settle"],
            ["update", True],
            ["text", "Hello again"],
            ["settle"],
            ["update", False],
            ["text", "Bye"],
            ["settle"],
        ],
    },
    {
        "name": "a reply with nothing to say",
        "chat": {"reply": ["🙂 ", "**…**"]},
        "steps": SPOKEN_TURN,
    },
    {
        "name": "two spoken turns",
        "steps": [["start", False], ["say"], ["settle"], ["say"], ["settle"]],
    },
    {
        "name": "speech recognition fails, then answers",
        "steps": [
            ["start", False],
            ["stt", "fail"],
            ["say"],
            ["settle"],
            ["stt", "ok"],
            ["say"],
            ["settle"],
        ],
    },
    {
        "name": "a turn on the GPU",
        "on_gpu": True,
        "steps": [["start", False], ["say"], ["settle"]],
    },
    {
        "name": "the GPU stops answering mid-conversation",
        "on_gpu": True,
        "gpu_unreachable": True,
        "steps": [["start", False], ["say"], ["settle"], ["say"], ["settle"]],
    },
    {
        "name": "the GPU stops answering, and Speaches fails too",
        "on_gpu": True,
        "gpu_unreachable": True,
        "steps": [
            ["start", False],
            ["stt", "fail"],
            ["say"],
            ["settle"],
            ["stt", "ok"],
            ["say"],
            ["settle"],
        ],
    },
    {
        "name": "the GPU stops answering, and the conversation starts again",
        "on_gpu": True,
        "gpu_unreachable": True,
        "steps": [
            ["start", False],
            ["say"],
            ["settle"],
            ["start", False],
            ["say"],
            ["settle"],
        ],
    },
]


async def record() -> list[dict[str, Any]]:
    return [await run(scenario) for scenario in SCENARIOS]


def main() -> None:
    scenarios = asyncio.run(record())
    text = json.dumps({"scenarios": scenarios}, indent=1, ensure_ascii=False) + "\n"
    OUTPUT.write_text(text, encoding="utf-8")
    print(f"{len(text.encode()) // 1024} KiB: {len(scenarios)} scenarios")


if __name__ == "__main__":
    main()
