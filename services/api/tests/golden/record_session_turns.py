"""Record `session_turns.json`: what the Python api's `ConversationSession` sends, asks the model
and records when turns race each other, for `services/api/tests/session_turns.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_session_turns.py

The session runs as `tests/unit/test_session.py` runs it, over small in-memory fakes written here
as the Rust test writes its own (`tests/session_support/mod.rs`):
- `Chat`: `ScriptedChat`. Replies stream `reply`; with `hold`, a reply waits after its first chunk
  and a correction before answering, until the scenario's `release`. With `fail_after`, a reply
  raises `ProviderError("connection", FAILURE)` once that many chunks are out. Correction prompts
  are answered with `CORRECTION`.
- `Notebook`: the learning folder, remembering `memory`; the record it is given at the close is
  written out.
- the socket's `send` lets other tasks run first (`asyncio.sleep(0)`) when `send_yields` is set.
- the clock ticks 100 ms per read, as in `test_session.py`; the Rust test runs on its own clock,
  so latencies are recorded but not compared.

Each scenario lists its `steps`:
- `["start", topic]`: `session.start`, with `topic` or none;
- `["text", text]`: `input.text`, awaited;
- `["together", [first, second]]`: two `input.text` handled at once (`asyncio.gather`), as two
  turns landing together;
- `["interrupt"]`: `input.interrupt`;
- `["release"]`: the chat's hold is set;
- `["settle"]`: 50 turns of the event loop.

Every scenario ends with a settle and `close()`. The output holds, for each scenario:
- `events`: every event sent, as `model_dump(mode="json")` writes it;
- `prompts`: every stream asked of the model, in order: whether it was a correction prompt, and
  its messages as `[role, content]`;
- `turns`: the record's turns as the notebook was given them.
"""

import asyncio
import itertools
import json
from collections.abc import AsyncIterator, Sequence
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, cast

from pydantic import SecretStr

from vt_api.domain.llm import ChatMessage, ProviderError, environment_config
from vt_api.domain.notebook.session import SessionRecord
from vt_api.ports.llm import ChatModel
from vt_api.realtime.session import ConversationSession
from vt_api.services.learner import LearnerService
from vt_api.services.llm import LlmService
from vt_api.services.notebook import NotebookService
from vt_api.services.speech import SpeechService
from vt_contracts.learner import LearnerProfile
from vt_contracts.speech import SpeechSettings
from vt_contracts.ws import InputInterrupt, InputText, ServerEvent, SessionStart

OUTPUT = Path(__file__).with_name("session_turns.json")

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
FAILURE = "The connection dropped."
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


@dataclass
class Chat:
    reply: Sequence[str] = ("Nice", "! What did you do?")
    fail_after: int | None = None
    hold: asyncio.Event | None = None
    seen: list[list[ChatMessage]] = field(default_factory=list)

    async def stream(
        self, messages: Sequence[ChatMessage], *, max_tokens: int | None = None
    ) -> AsyncIterator[str]:
        self.seen.append(list(messages))
        if "corrections as JSON" in messages[0].content:
            if self.hold:
                await self.hold.wait()
            yield CORRECTION
            return
        for index, chunk in enumerate(self.reply):
            if index == self.fail_after:
                raise ProviderError("connection", FAILURE)
            if index == 1 and self.hold:
                await self.hold.wait()
            yield chunk
        if self.fail_after == len(self.reply):
            raise ProviderError("connection", FAILURE)

    async def list_models(self) -> list[str]:
        return []


class Saved:
    """A settings store with nothing saved."""

    async def load(self) -> None:
        return None

    async def save(self, value: object) -> None:
        raise NotImplementedError

    async def clear(self) -> None:
        raise NotImplementedError


class Unused:
    """A speech port the scenarios never reach (they type)."""

    def __getattr__(self, name: str) -> object:
        raise AssertionError(f"the session used the speech fakes: {name}")


@dataclass
class Notebook:
    memory_text: str = ""
    records: list[SessionRecord] = field(default_factory=list)

    async def memory(self) -> str:
        return self.memory_text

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
    if scenario.get("hold"):
        chat.hold = asyncio.Event()
    events: list[ServerEvent] = []
    notebook = Notebook(memory_text=scenario.get("memory", ""))
    send_yields = scenario.get("send_yields", False)
    ticks = itertools.count()

    async def send(event: ServerEvent) -> None:
        if send_yields:
            await asyncio.sleep(0)
        events.append(event)

    async def send_audio(pcm: bytes) -> None:
        raise AssertionError("the scenarios are silent")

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
        stt=unused,
        tts=unused,
        recognition_server=unused,
        voice_server=unused,
        files=None,
        defaults=DEFAULTS,
    )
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
            case ["start", topic]:
                await session.handle(SessionStart(topic=topic))
            case ["text", text]:
                await session.handle(InputText(text=text))
            case ["together", [first, second]]:
                await asyncio.gather(
                    session.handle(InputText(text=first)), session.handle(InputText(text=second))
                )
            case ["interrupt"]:
                await session.handle(InputInterrupt())
            case ["release"]:
                assert chat.hold is not None
                chat.hold.set()
            case ["settle"]:
                await _settle()
            case _:
                raise AssertionError(f"unknown step {step!r}")
    await _settle()
    await session.close()
    [record] = notebook.records
    return {
        **scenario,
        "events": [event.model_dump(mode="json") for event in events],
        "prompts": [
            {
                "correction": "corrections as JSON" in messages[0].content,
                "messages": [[m.role, m.content] for m in messages],
            }
            for messages in chat.seen
        ],
        "turns": [
            {
                "turn_id": turn.turn_id,
                "source": turn.source,
                "learner": turn.learner,
                "tutor": turn.tutor,
                "interrupted": turn.interrupted,
                "correction": None
                if turn.correction is None
                else {
                    "corrected": turn.correction.corrected,
                    "items": [item.model_dump(mode="json") for item in turn.correction.items],
                },
            }
            for turn in record.turns
        ],
    }


SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "a text turn",
        "steps": [["start", None], ["text", "I have went to the beach"], ["settle"]],
    },
    {
        "name": "two turns in a row, on a topic, with memory",
        "memory": "What you know about the learner:\n- Goal: $work.",
        "steps": [
            ["start", "holidays at $5"],
            ["text", "Hello"],
            ["settle"],
            ["text", "I like the sea"],
            ["settle"],
        ],
    },
    {
        "name": "a new message interrupts the reply",
        "hold": True,
        "steps": [
            ["start", None],
            ["text", "Hello"],
            ["settle"],
            ["text", "Wait, one more thing"],
            ["release"],
            ["settle"],
            ["text", "And another"],
            ["settle"],
        ],
    },
    {
        "name": "an explicit interrupt, twice",
        "hold": True,
        "steps": [
            ["start", None],
            ["text", "Hello"],
            ["settle"],
            ["interrupt"],
            ["interrupt"],
            ["release"],
            ["settle"],
            ["text", "Again"],
            ["settle"],
        ],
    },
    {
        "name": "two turns land together",
        "steps": [["start", None], ["together", ["First", "Second"]], ["settle"]],
    },
    {
        "name": "two turns land together on a socket that yields",
        "send_yields": True,
        "steps": [["start", None], ["together", ["First", "Second"]], ["settle"]],
    },
    {
        "name": "two held turns land together on a socket that yields",
        "send_yields": True,
        "hold": True,
        "steps": [
            ["start", None],
            ["together", ["First", "Second"]],
            ["settle"],
            ["release"],
            ["settle"],
        ],
    },
    {
        "name": "a reply that fails after its first chunk",
        "chat": {"fail_after": 1},
        "steps": [
            ["start", None],
            ["text", "Hello"],
            ["settle"],
            ["text", "Again"],
            ["settle"],
        ],
    },
    {
        "name": "a reply that fails once all its chunks are out",
        "chat": {"fail_after": 2},
        "steps": [["start", None], ["text", "Hello"], ["settle"], ["text", "Again"], ["settle"]],
    },
    {
        "name": "a reply that fails before its first chunk",
        "chat": {"fail_after": 0},
        "steps": [["start", None], ["text", "Hello"], ["settle"], ["text", "Again"], ["settle"]],
    },
    {
        "name": "an empty reply",
        "chat": {"reply": []},
        "steps": [["start", None], ["text", "Hello"], ["settle"], ["text", "Again"], ["settle"]],
    },
    {
        "name": "the history sent is the last twenty messages",
        "steps": [["start", None]]
        + [step for n in range(1, 13) for step in (["text", f"Message {n}"], ["settle"])],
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
