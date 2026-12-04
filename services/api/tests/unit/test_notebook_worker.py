"""The note-taking worker (spec: "The pipeline", "`progress.md`", "Exercises", "Guides",
"Material requests and triggers", "`.tutor/state.json`", "Security and privacy").

After a conversation, the worker runs the Notes pass on its note (front matter keys, progress
operations, exercise verdicts, requests), then the material: what the learner asked for, always,
and with Automatic material on, up to two automatic items. It works on a real folder in a temp
dir (`LocalFolderStore`), through the real `LlmService` whose chat models are scripted per kind
of prompt (Notes, plan, exercises, guide) and record what they were sent, with a fixed clock and
fixed ids.

How these tests drive it: `run()` runs in a background task for the whole test, and `drain()`
returns once the queue is empty and the worker idle. A failed Notes job queues no note again
(neither its own nor the other pending ones: in an outage each pending note is tried once), so
a note fails at most once per `enqueue_notes`; the per-run limit is seen by enqueuing it again
and again. What the learner does while a model
writes is a `during` hook on the scripted model; what happens between the worker's read and
its write is a store wrapper.
"""

import asyncio
import builtins
import itertools
import json
import logging
import os
from collections.abc import AsyncIterator, Awaitable, Callable, Sequence
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta, timezone
from pathlib import Path, PurePosixPath
from string import Template
from typing import Literal, Protocol

import pytest
from pydantic import SecretStr

from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.domain.llm import (
    ChatMessage,
    ProviderConfig,
    ProviderError,
    RegisteredProvider,
    SavedLlmSettings,
    TaskAssignment,
    environment_config,
)
from vt_api.domain.notebook.exercises import (
    ExerciseItem,
    ExerciseSet,
    FilledItem,
    Verdict,
    append_set,
    write_verdicts,
)
from vt_api.domain.notebook.frontmatter import join_front_matter, set_keys, split_front_matter
from vt_api.domain.notebook.paths import session_path
from vt_api.domain.notebook.progress import PROGRESS_BODY, Goal, read_progress
from vt_api.domain.notebook.session import SessionRecord, render_session_note
from vt_api.domain.notebook.state import (
    CreatedFile,
    ExerciseItemRecord,
    NotebookState,
    QueuedRequest,
    dump_state,
    parse_state,
)
from vt_api.ports import notebook as ports
from vt_api.ports.llm import ChatModel
from vt_api.ports.notebook import FileText, FolderStore, FolderUnavailableError, Stamp
from vt_api.services.learner import LearnerService
from vt_api.services.llm import LlmService
from vt_api.services.notebook_worker import (
    AUTO_ITEMS_PER_CONVERSATION,
    MATERIAL_MAX_TOKENS,
    MAX_REQUEST_ATTEMPTS,
    NOTES_MAX_TOKENS,
    RUN_ATTEMPTS,
    TRANSCRIPT_BUDGET,
    NotebookWorker,
)
from vt_api.services.provider_gate import ProviderGate
from vt_api.teacher import prompts
from vt_contracts.learner import LearnerProfile
from vt_contracts.llm import ENVIRONMENT_PROVIDER_ID, TaskInput

# Built, not literals: secret scanners flag key-like literals.
KEY = "fake" * 3 + "3456"
"""The environment provider's key: Notes and Material run on it unless a test moves Notes."""
CLOUD_KEY = "fake" * 3 + "7890"

ENV = ENVIRONMENT_PROVIDER_ID
CLOUD = "cloud"
LOCAL = "local"
"""A local server with no key."""
CONVERSATION_MODEL = "gemma-3-4b-it-q4"
NOTES_MODEL = "notes-model"
MATERIAL_MODEL = "material-model"
OTHER_NOTES_MODEL = "other-notes-model"

ENVIRONMENT = environment_config(
    kind="ollama_cloud",
    base_url="https://ollama.com",
    model=CONVERSATION_MODEL,
    api_key=SecretStr(KEY),
)
CLOUD_PROVIDER = RegisteredProvider(
    id=CLOUD,
    name="Anthropic at work",
    kind="anthropic",
    base_url="https://api.anthropic.com",
    api_key=SecretStr(CLOUD_KEY),
)
LOCAL_PROVIDER = RegisteredProvider(
    id=LOCAL,
    name="Ollama at home",
    kind="ollama",
    base_url="http://localhost:11434",
    api_key=SecretStr(""),
)

BUENOS_AIRES = timezone(timedelta(hours=-3))
NOW = datetime(2026, 12, 1, 16, 0, tzinfo=BUENOS_AIRES)
"""The fixed clock."""
TODAY = date(2026, 12, 1)
EARLIER = date(2026, 11, 25)
STARTED = datetime(2026, 12, 1, 15, 30, 12, tzinfo=BUENOS_AIRES)
STARTED_2 = datetime(2026, 12, 1, 18, 5, 0, tzinfo=BUENOS_AIRES)
K_SESSIONS = (
    datetime(2026, 11, 20, 10, 0, tzinfo=BUENOS_AIRES),
    datetime(2026, 11, 22, 10, 0, tzinfo=BUENOS_AIRES),
    datetime(2026, 11, 24, 10, 0, tzinfo=BUENOS_AIRES),
)
"""Three done notes that share the mistake key `k`: it recurs."""

NOTE = session_path(STARTED, set())
NOTE_2 = session_path(STARTED_2, set())
PROGRESS = PurePosixPath("progress.md")
STATE = PurePosixPath(".tutor/state.json")
PHRASAL_FILE = PurePosixPath("exercises/phrasal-verbs.md")
K_FILE = PurePosixPath("exercises/k.md")
TOP = PurePosixPath()
"""The learning folder itself, as the directory to scan."""

TIMEOUT_S = 10.0
"""Long enough never to fire on a working worker; a broken one fails instead of hanging."""

SAID = "Yesterday I goed to an interview."
TITLE = "Practising a job interview"
SUMMARY = "Habló de una entrevista de trabajo y practicó el pasado."
INTERVIEW = "Hold a job interview in English"
EXPERIENCE = "Talk about my work experience"
FOCUS = "Irregular past forms when telling stories."
PAST_LABEL = "Pasado simple irregular"
VOCABULARY = {
    "term": "to be in charge of",
    "meaning": "ser responsable de",
    "example": "I was in charge of the budget.",
}
K_LABEL = "Articles with countable nouns"
K_EXAMPLE = "I have car → I have a car"
K_MISTAKE: dict[str, object] = {"key": "k", "label": K_LABEL, "examples": [K_EXAMPLE]}
PHRASAL_REQUEST = "phrasal verbs exercises"
DOWN = "The provider failed (HTTP 503): overloaded."
NO_JSON = "The answer has no JSON object."

PLAN_PHRASAL = json.dumps({"kind": "exercises", "title": "Phrasal verbs", "key": "phrasal-verbs"})
EXERCISE_SET = json.dumps(
    {
        "title": "Phrasal verbs",
        "items": [
            {"prompt": "Can you ____ the music down?", "answers": ["turn"]},
            {"prompt": "I ____ up at seven every day.", "answers": ["get"]},
            {"prompt": "She ____ after her little brother.", "answers": ["looks"]},
            {"prompt": "We ran ____ of milk.", "answers": ["out"]},
            {"prompt": "Don't give ____ now!", "answers": ["up"]},
        ],
    }
)


def _plan_guide(title: str, category: str = "Job interviews") -> str:
    return json.dumps(
        {"kind": "guide", "title": title, "category": category, "outline": ["Your last job"]}
    )


def _guide_markdown(title: str) -> str:
    return f"# {title}\n\n## Your last job\n\nUse the past simple: *I worked at a bank.*\n"


def _notes(**fields: object) -> str:
    """A valid Notes answer; `fields` replace the defaults."""
    answer: dict[str, object] = {
        "title": TITLE,
        "summary": SUMMARY,
        "topic": "Job interview",
        "mistakes": [],
        "vocabulary": [],
        "progress": {},
        "verdicts": [],
        "requests": [],
    }
    answer.update(fields)
    return json.dumps(answer, ensure_ascii=False)


# ---------------------------------------------------------------- the folder's files


def _pending_note(started: datetime = STARTED) -> str:
    """The note a conversation leaves: `notes: pending`."""
    record = SessionRecord(started=started, level="B1", conversation_model="Ollama · gemma")
    record.learner("t1", SAID, "text")
    record.tutor("t1", "That sounds exciting! How did it go?", interrupted=False)
    return render_session_note(record, started + timedelta(minutes=20))


def _done_note(started: datetime, mistakes: Sequence[dict[str, object]] = (K_MISTAKE,)) -> str:
    """A note an earlier pass completed."""
    meta: dict[str, object] = {
        "type": "session",
        "started": started.isoformat(),
        "ended": (started + timedelta(minutes=20)).isoformat(),
        "level": "B1",
        "conversation_model": "Ollama · gemma",
        "notes": "done",
        "notes_attempts": 0,
        "notes_error": None,
        "title": "An earlier conversation",
        "summary": "Practicó artículos.",
        "topic": "shopping",
        "mistakes": list(mistakes),
    }
    return join_front_matter(meta, "\n## Conversation\n\n**You:** I have car.\n\n")


def _progress_file(goals: list[dict[str, object]]) -> str:
    meta: dict[str, object] = {"type": "progress", "goals": goals, "focus": None, "advice": []}
    return join_front_matter(meta, PROGRESS_BODY)


def _state_json(**fields: object) -> str:
    return dump_state(NotebookState.model_validate(fields))


# ---------------------------------------------------------------- fakes

type Kind = Literal["notes", "plan", "exercises", "guide"]
type Answer = str | ProviderError


def _start(template: Template) -> str:
    return template.template.split(" for an English learner")[0]


_PROMPTS: dict[Kind, str] = {
    "notes": _start(prompts.NOTES),
    "plan": _start(prompts.MATERIAL_PLAN),
    "exercises": _start(prompts.EXERCISES),
    "guide": _start(prompts.GUIDE),
}
"""How each system prompt starts ("You take notes", "You plan study material", ...)."""


def _kind(messages: Sequence[ChatMessage]) -> Kind:
    system = messages[0].content
    for kind, start in _PROMPTS.items():
        if messages[0].role == "system" and system.startswith(start):
            return kind
    msg = f"not a note-taker prompt: {system[:80]!r}"
    raise AssertionError(msg)


@dataclass
class ScriptedModel:
    """One model name. Answers each kind of prompt from its script, in order, then with
    `always[kind]`; an answer that is a `ProviderError` is raised. Unscripted calls fail like a
    provider would. Every call is recorded (with the output budget it asked for, in `budgets`),
    and logged in `events` as `("call", name)`.
    `during[kind]` is awaited once, in the next call of that kind, before it answers: what the
    learner (or the api) does while the model writes."""

    name: str
    events: list[tuple[str, str]]
    scripts: dict[Kind, list[Answer]] = field(default_factory=dict)
    always: dict[Kind, Answer] = field(default_factory=dict)
    calls: list[tuple[Kind, list[ChatMessage]]] = field(default_factory=list)
    budgets: list[tuple[Kind, int | None]] = field(default_factory=list)
    """`max_tokens` of every call, in order."""
    called: asyncio.Event = field(default_factory=asyncio.Event)
    during: dict[Kind, Callable[[], Awaitable[object]]] = field(default_factory=dict)

    def answer(self, kind: Kind, *answers: Answer) -> None:
        self.scripts.setdefault(kind, []).extend(answers)

    def seen(self, kind: Kind) -> list[list[ChatMessage]]:
        """The messages of every call of this kind, in order."""
        return [messages for called, messages in self.calls if called == kind]

    async def stream(
        self, messages: Sequence[ChatMessage], *, max_tokens: int | None = None
    ) -> AsyncIterator[str]:
        kind = _kind(messages)
        self.calls.append((kind, list(messages)))
        self.budgets.append((kind, max_tokens))
        self.events.append(("call", self.name))
        self.called.set()
        await asyncio.sleep(0)  # a provider answers later: the rest of the api runs meanwhile
        if (meanwhile := self.during.pop(kind, None)) is not None:
            await meanwhile()
        queued = self.scripts.get(kind)
        answer = queued.pop(0) if queued else self.always.get(kind)
        if answer is None:
            raise ProviderError("unavailable", f"{self.name} has nothing scripted for {kind}.")
        if isinstance(answer, ProviderError):
            raise ProviderError(answer.reason, answer.message)
        middle = len(answer) // 2  # in two chunks: the worker joins them
        yield answer[:middle]
        yield answer[middle:]

    async def list_models(self) -> list[str]:
        return [self.name]


class WatchedGate(ProviderGate):
    """The real gate, logging each `wait_free` in `events` as `("wait", provider_id)`; `waiting`
    is set when one has to wait."""

    def __init__(self, events: list[tuple[str, str]]) -> None:
        super().__init__()
        self._events = events
        self.waiting = asyncio.Event()

    async def wait_free(self, provider_id: str) -> None:
        self._events.append(("wait", provider_id))
        if self.busy(provider_id):
            self.waiting.set()
        await super().wait_free(provider_id)


class SavedLlm:
    """The saved LLM settings (`LlmConfigRepository`)."""

    def __init__(self, saved: SavedLlmSettings | None) -> None:
        self.saved = saved

    async def load(self) -> SavedLlmSettings | None:
        return self.saved

    async def save(self, settings: SavedLlmSettings) -> None:
        self.saved = settings

    async def clear(self) -> None:
        self.saved = None


def _settings(notes_provider: str = ENV, notes_model: str = NOTES_MODEL) -> SavedLlmSettings:
    """Notes and Material on their own models; Material always on the environment's provider."""
    return SavedLlmSettings(
        providers=(CLOUD_PROVIDER, LOCAL_PROVIDER),
        tasks={
            "notes": TaskAssignment(notes_provider, notes_model),
            "material": TaskAssignment(ENV, MATERIAL_MODEL),
        },
    )


class NoSavedProfile:
    """The learner never saved a profile: the environment's (B1, Spanish explanations)."""

    async def load(self) -> LearnerProfile | None:
        return None

    async def save(self, profile: LearnerProfile) -> None:
        raise AssertionError("the worker never saves the profile")


class Switch:
    """Automatic material, as the service reads it from the settings."""

    def __init__(self, on: bool) -> None:
        self.on = on

    async def __call__(self) -> bool:
        return self.on


class PassThrough:
    """The local folder as it is; the wrappers below change one thing about it."""

    def __init__(self, inner: LocalFolderStore) -> None:
        self._inner = inner

    @property
    def root(self) -> Path:
        return self._inner.root

    async def ensure(self) -> None:
        await self._inner.ensure()

    async def read(self, path: PurePosixPath) -> FileText | None:
        return await self._inner.read(path)

    async def write(self, path: PurePosixPath, text: str) -> None:
        await self._inner.write(path, text)

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        return await self._inner.write_if_unchanged(path, text, expected)

    async def list(
        self, directory: PurePosixPath, *, recursive: bool = False
    ) -> builtins.list[PurePosixPath]:
        return await self._inner.list(directory, recursive=recursive)

    async def scan(
        self, directory: PurePosixPath = TOP, *, recursive: bool = True
    ) -> builtins.list[ports.Entry]:
        return await self._inner.scan(directory, recursive=recursive)

    async def make_folder(self, path: PurePosixPath) -> None:
        await self._inner.make_folder(path)

    async def move(self, source: PurePosixPath, target: PurePosixPath) -> None:
        await self._inner.move(source, target)

    async def trash(self, path: PurePosixPath) -> PurePosixPath:
        return await self._inner.trash(path)


class EditOnFirstWrite(PassThrough):
    """The local folder, except that the learner saves `edit(text)` to `path` right before the
    worker's first guarded write of it: the write finds the file changed since it was read."""

    def __init__(
        self, inner: LocalFolderStore, path: PurePosixPath, edit: Callable[[str], str]
    ) -> None:
        super().__init__(inner)
        self._path = path
        self._edit = edit
        self.edited = False

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        if path == self._path and not self.edited:
            self.edited = True
            current = await self._inner.read(path)
            assert current is not None
            await self._inner.write(path, self._edit(current.text))
        return await self._inner.write_if_unchanged(path, text, expected)


class AlwaysSaving(PassThrough):
    """The learner's editor (or a sync tool that rewrites what it syncs) saves the files
    `watched` picks again right before every guarded write of them: the worker never finds one
    as it read it."""

    def __init__(self, inner: LocalFolderStore, watched: Callable[[PurePosixPath], bool]) -> None:
        super().__init__(inner)
        self._watched = watched

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        if self._watched(path) and (current := await self._inner.read(path)) is not None:
            await self._inner.write(path, current.text + "\n")
        return await self._inner.write_if_unchanged(path, text, expected)


class HeldAfterWrite(PassThrough):
    """Writes `path` as asked, then holds the worker there until `release` is set: the moment
    the api's shutdown (`NotebookService.aclose`) cancels it in the middle of a pass."""

    def __init__(self, inner: LocalFolderStore, path: PurePosixPath) -> None:
        super().__init__(inner)
        self._path = path
        self.reached = asyncio.Event()
        self.release = asyncio.Event()

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        written = await self._inner.write_if_unchanged(path, text, expected)
        if path == self._path:
            self.reached.set()
            await self.release.wait()
        return written


class GoneOnFirstRead(PassThrough):
    """The learner deletes `path` in the instant between the worker listing the folder and
    reading the file."""

    def __init__(self, inner: LocalFolderStore, path: PurePosixPath) -> None:
        super().__init__(inner)
        self._path = path

    async def read(self, path: PurePosixPath) -> FileText | None:
        if path == self._path and (self.root / path).exists():
            (self.root / path).unlink()
        return await self._inner.read(path)


class Unreadable(PassThrough):
    """A folder whose drive went away."""

    async def read(self, path: PurePosixPath) -> FileText | None:
        raise FolderUnavailableError(
            "The learning folder could not be read: Input/output error.",
            reason="Input/output error",
        )


def _meanwhile(action: Callable[[], object]) -> Callable[[], Awaitable[None]]:
    """A `during` hook that does `action` while the model writes."""

    async def hook() -> None:
        action()

    return hook


@dataclass
class Lab:
    """One learning folder and a running worker over it."""

    root: Path
    worker: NotebookWorker
    gate: WatchedGate
    llm: LlmService
    saved: SavedLlm
    switch: Switch
    lock: asyncio.Lock
    events: list[tuple[str, str]]
    notes: ScriptedModel
    material: ScriptedModel
    other: ScriptedModel
    stores: dict[Path, FolderStore]
    task: asyncio.Task[None]
    """The running `run()`: cancelling it is what `NotebookService.aclose` does."""

    async def drain(self) -> None:
        async with asyncio.timeout(TIMEOUT_S):
            await self.worker.drain()

    async def pass_for(self, path: PurePosixPath) -> None:
        """Queue the Notes pass for `path` and wait until everything it led to is done."""
        self.worker.enqueue_notes(self.root, path)
        await self.drain()

    def put(self, path: PurePosixPath, text: str) -> None:
        """A file the learner (or an earlier run) left in the folder."""
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")

    def text(self, path: PurePosixPath) -> str:
        return (self.root / path).read_text(encoding="utf-8")

    def exists(self, path: PurePosixPath) -> bool:
        return (self.root / path).exists()

    def meta(self, path: PurePosixPath) -> dict[str, object]:
        return split_front_matter(self.text(path))[0]

    def state(self) -> NotebookState:
        return parse_state(self.text(STATE))


def _put_recurring_k(lab: Lab) -> None:
    for started in K_SESSIONS:
        lab.put(session_path(started, set()), _done_note(started))


def _put_recurring(lab: Lab, *keys: str) -> None:
    """Three done notes that all share these mistake keys: every one of them recurs."""
    mistakes: list[dict[str, object]] = [
        {"key": key, "label": f"Mistake {key}", "examples": [f"{key}!"]} for key in keys
    ]
    for started in K_SESSIONS:
        lab.put(session_path(started, set()), _done_note(started, mistakes))


class MakeLab(Protocol):
    def __call__(
        self,
        name: str = "folder",
        *,
        auto: bool = False,
        notes_provider: str = ENV,
        wrap: Callable[[LocalFolderStore], FolderStore] | None = None,
    ) -> Lab: ...


@pytest.fixture
async def make_lab(tmp_path: Path) -> AsyncIterator[MakeLab]:
    running: list[asyncio.Task[None]] = []

    def make(
        name: str = "folder",
        *,
        auto: bool = False,
        notes_provider: str = ENV,
        wrap: Callable[[LocalFolderStore], FolderStore] | None = None,
    ) -> Lab:
        root = tmp_path / name
        (root / "sessions").mkdir(parents=True)
        events: list[tuple[str, str]] = []
        notes = ScriptedModel(NOTES_MODEL, events)
        material = ScriptedModel(MATERIAL_MODEL, events)
        other = ScriptedModel(OTHER_NOTES_MODEL, events)
        models = {model.name: model for model in (notes, material, other)}

        def chat_models(provider: ProviderConfig) -> ChatModel:
            return models[provider.model]

        saved = SavedLlm(_settings(notes_provider))
        llm = LlmService(repository=saved, chat_models=chat_models, environment=ENVIRONMENT)
        learner = LearnerService(
            repository=NoSavedProfile(),
            environment=LearnerProfile(level="B1", explanations="native"),
            native_language="es",
        )
        stores: dict[Path, FolderStore] = {}

        def folders(folder: Path) -> FolderStore:
            if folder not in stores:
                local = LocalFolderStore(folder)
                stores[folder] = wrap(local) if wrap is not None else local
            return stores[folder]

        gate = WatchedGate(events)
        switch = Switch(auto)
        lock = asyncio.Lock()
        ids = itertools.count(1)
        worker = NotebookWorker(
            llm=llm,
            learner=learner,
            folders=folders,
            gate=gate,
            auto_material=switch,
            now=lambda: NOW,
            new_id=lambda: f"id-{next(ids)}",
            state_lock=lock,
        )
        task = asyncio.create_task(worker.run())
        running.append(task)
        return Lab(
            root=root,
            worker=worker,
            gate=gate,
            llm=llm,
            saved=saved,
            switch=switch,
            lock=lock,
            events=events,
            notes=notes,
            material=material,
            other=other,
            stores=stores,
            task=task,
        )

    yield make
    for task in running:
        task.cancel()
    await asyncio.gather(*running, return_exceptions=True)


# ---------------------------------------------------------------- constants


def test_constants() -> None:
    assert RUN_ATTEMPTS == 3
    assert MAX_REQUEST_ATTEMPTS == 5
    assert AUTO_ITEMS_PER_CONVERSATION == 2
    assert TRANSCRIPT_BUDGET == 24_000
    assert NOTES_MAX_TOKENS == 4096
    assert MATERIAL_MAX_TOKENS == 8192


# ---------------------------------------------------------------- the Notes pass


async def test_notes_pass_completes_note_and_progress(make_lab: MakeLab) -> None:
    lab = make_lab()
    original = _pending_note()
    lab.put(NOTE, original)
    lab.notes.answer(
        "notes",
        _notes(
            mistakes=[
                {"key": "Past Simple Irregular", "label": PAST_LABEL, "examples": [SAID]},
            ],
            vocabulary=[VOCABULARY],
            progress={"add_goals": [INTERVIEW], "focus": FOCUS},
        ),
    )

    await lab.pass_for(NOTE)

    meta = lab.meta(NOTE)
    assert meta["notes"] == "done"
    assert meta["title"] == TITLE
    assert meta["summary"] == SUMMARY
    assert meta["topic"] == "job-interview"
    assert meta["mistakes"] == [
        {"key": "past-simple-irregular", "label": PAST_LABEL, "examples": [SAID]}
    ]
    assert meta["vocabulary"] == [VOCABULARY]
    assert meta["requests"] == []
    assert meta["notes_error"] is None
    assert meta["notes_attempts"] == 0
    before, body = split_front_matter(original)
    for key in ("type", "started", "ended", "level", "conversation_model"):
        assert meta[key] == before[key]
    assert split_front_matter(lab.text(NOTE))[1] == body  # byte for byte
    assert lab.text(NOTE).endswith(body)

    progress = read_progress(lab.text(PROGRESS))
    assert progress.goals == [Goal(id="g1", title=INTERVIEW, status="active", since=TODAY)]
    assert progress.focus == FOCUS
    assert progress.updated == NOW
    assert lab.state().agent_focus == FOCUS  # what the agent wrote, to tell the learner's apart

    (messages,) = lab.notes.seen("notes")
    assert SAID in messages[-1].content  # the transcript


async def test_notes_pass_retries_bad_json_once(make_lab: MakeLab) -> None:
    lab = make_lab("retried")
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", "oops", _notes())

    await lab.pass_for(NOTE)

    meta = lab.meta(NOTE)
    assert meta["notes"] == "done"
    assert meta["notes_attempts"] == 0  # a retry inside one attempt is not a failed attempt
    first, second = lab.notes.seen("notes")
    assert second[: len(first)] == first
    assert second[-2] == ChatMessage("assistant", "oops")
    assert second[-1].role == "user"
    assert NO_JSON.rstrip(".") in second[-1].content

    failing = make_lab("failing")
    failing.put(NOTE, _pending_note())
    failing.notes.answer("notes", "oops", "still oops")

    await failing.pass_for(NOTE)

    meta = failing.meta(NOTE)
    assert meta["notes"] == "pending"
    assert meta["notes_attempts"] == 1
    assert meta["notes_error"] == NO_JSON
    assert len(failing.notes.seen("notes")) == 2  # one answer and its one retry, no more
    assert failing.worker.last_error is not None


COMPATIBLE = "compatible"
OPENAI_COMPATIBLE = "openai-compatible"
BUDGET_PROVIDERS = (
    CLOUD_PROVIDER,  # `anthropic`
    LOCAL_PROVIDER,  # `ollama`
    RegisteredProvider(
        id=COMPATIBLE,
        name="A Messages API proxy",
        kind="anthropic_compatible",
        base_url="https://proxy.example/anthropic",
        api_key=SecretStr(CLOUD_KEY),
    ),
    RegisteredProvider(
        id=OPENAI_COMPATIBLE,
        name="llama.cpp at home",
        kind="openai_compatible",
        base_url="http://localhost:8081/v1",
        api_key=SecretStr(""),
    ),
)
"""One registered provider per protocol, plus `anthropic_compatible`."""


@pytest.mark.parametrize(
    ("notes_on", "material_on", "notes_budget", "material_budget"),
    [
        pytest.param(
            CLOUD, COMPATIBLE, NOTES_MAX_TOKENS, MATERIAL_MAX_TOKENS, id="both-on-messages-api"
        ),
        pytest.param(OPENAI_COMPATIBLE, ENV, None, None, id="openai-and-ollama-protocols"),
        pytest.param(LOCAL, CLOUD, None, MATERIAL_MAX_TOKENS, id="only-material-on-anthropic"),
        pytest.param(
            COMPATIBLE,
            OPENAI_COMPATIBLE,
            NOTES_MAX_TOKENS,
            None,
            id="only-notes-on-anthropic-compatible",
        ),
    ],
)
async def test_every_model_call_asks_for_its_tasks_output_budget(
    make_lab: MakeLab,
    notes_on: str,
    material_on: str,
    notes_budget: int | None,
    material_budget: int | None,
) -> None:
    """On a provider that speaks the Messages API (`anthropic`, `anthropic_compatible`), every
    Notes call asks for `NOTES_MAX_TOKENS` and every material call (plan, exercises, guide;
    requested or automatic) for `MATERIAL_MAX_TOKENS`, retries included: the protocol needs a
    limit, and the adapter's default of 1024 tokens cuts a long note's JSON (and its retry the
    same way) and ends a guide mid-sentence. On the OpenAI and Ollama protocols every call
    leaves the limit to the provider (`None`): OpenAI's reasoning models refuse `max_tokens`,
    some models allow fewer output tokens, and a local server may count the budget against a
    small context. Each task follows its own provider."""
    lab = make_lab(auto=True)
    lab.saved.saved = SavedLlmSettings(
        providers=BUDGET_PROVIDERS,
        tasks={
            "notes": TaskAssignment(notes_on, NOTES_MODEL),
            "material": TaskAssignment(material_on, MATERIAL_MODEL),
        },
    )
    _put_recurring_k(lab)  # one automatic set, for `k`
    lab.put(NOTE, _pending_note())
    guide_request = "a guide with phrases for job interviews"
    lab.notes.answer(
        "notes",
        "oops",  # retried
        _notes(
            requests=[PHRASAL_REQUEST, guide_request],
            progress={"add_goals": [INTERVIEW]},  # one automatic guide
        ),
    )
    lab.material.answer(
        "plan",
        "oops",  # retried
        PLAN_PHRASAL,
        _plan_guide("Phrases for job interviews"),
        _plan_guide(INTERVIEW),
    )
    lab.material.answer("exercises", "oops", EXERCISE_SET, EXERCISE_SET)  # the first retried
    lab.material.answer(
        "guide", _guide_markdown("Phrases for job interviews"), _guide_markdown(INTERVIEW)
    )

    await lab.pass_for(NOTE)

    # Not vacuous: every call of every kind was made, the retries too, and all of it written.
    assert lab.state().requests == []
    assert len(lab.state().created) == 4  # two requested, two automatic
    assert lab.notes.budgets == [("notes", notes_budget)] * 2
    assert sorted(lab.material.budgets, key=str) == sorted(
        [("plan", material_budget)] * 4
        + [("exercises", material_budget)] * 3
        + [("guide", material_budget)] * 2,
        key=str,
    )


async def test_failed_notes_stop_after_three_attempts_per_run(make_lab: MakeLab) -> None:
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.notes.always["notes"] = ProviderError("unavailable", DOWN)

    for _ in range(RUN_ATTEMPTS + 2):
        lab.worker.enqueue_notes(lab.root, NOTE)
        await lab.drain()

    meta = lab.meta(NOTE)
    assert meta["notes"] == "pending"
    assert meta["notes_attempts"] == 3
    assert meta["notes_error"] == DOWN
    assert len(lab.notes.calls) == 3
    assert lab.worker.last_error is not None
    assert DOWN.rstrip(".") in lab.worker.last_error

    await lab.worker.recover(lab.root)  # the same run: still over the limit
    await lab.drain()

    assert len(lab.notes.calls) == 3


async def test_a_new_notes_model_gives_a_fresh_budget(make_lab: MakeLab) -> None:
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.notes.always["notes"] = ProviderError("unavailable", DOWN)
    for _ in range(RUN_ATTEMPTS):
        lab.worker.enqueue_notes(lab.root, NOTE)
        await lab.drain()
    assert lab.meta(NOTE)["notes_attempts"] == 3

    lab.saved.saved = _settings(notes_model=OTHER_NOTES_MODEL)  # the learner picks another model
    lab.other.answer("notes", _notes())
    await lab.worker.recover(lab.root)
    await lab.drain()

    assert lab.meta(NOTE)["notes"] == "done"
    assert len(lab.other.calls) == 1
    assert len(lab.notes.calls) == 3


STARTED_3 = datetime(2026, 12, 1, 20, 0, 0, tzinfo=BUENOS_AIRES)
NOTE_3 = session_path(STARTED_3, set())


async def test_an_outage_does_not_spend_every_retry(make_lab: MakeLab) -> None:
    """The Notes provider is down with two notes pending. A failed pass must not queue the other
    pending notes: two notes would hand the turn back and forth until each had used all its
    `RUN_ATTEMPTS` in a few seconds, and none would be left for when the provider is back. Each
    note is tried once; the next pass that succeeds picks up the rest."""
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.put(NOTE_2, _pending_note(STARTED_2))
    lab.notes.always["notes"] = ProviderError("unavailable", DOWN)

    await lab.worker.recover(lab.root)
    await lab.drain()

    assert len(lab.notes.seen("notes")) == 2  # one call per note, no more
    for note in (NOTE, NOTE_2):
        meta = lab.meta(note)
        assert meta["notes"] == "pending"
        assert meta["notes_attempts"] == 1
        assert meta["notes_error"] == DOWN

    lab.notes.always["notes"] = _notes()  # the provider is back
    lab.put(NOTE_3, _pending_note(STARTED_3))  # the next conversation
    await lab.pass_for(NOTE_3)

    for note in (NOTE, NOTE_2, NOTE_3):
        assert lab.meta(note)["notes"] == "done"
    assert len(lab.notes.seen("notes")) == 5


async def test_notes_error_is_at_most_300_characters(make_lab: MakeLab) -> None:
    long = "The provider failed (HTTP 500): " + "overloaded, " * 60
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.notes.always["notes"] = ProviderError("unavailable", long)

    await lab.pass_for(NOTE)

    error = lab.meta(NOTE)["notes_error"]
    assert isinstance(error, str)
    assert 0 < len(error) <= 300
    assert error.startswith("The provider failed (HTTP 500): overloaded")


async def test_done_or_missing_note_is_skipped(make_lab: MakeLab) -> None:
    lab = make_lab()
    done_path = session_path(K_SESSIONS[0], set())
    done = _done_note(K_SESSIONS[0])
    lab.put(done_path, done)

    lab.worker.enqueue_notes(lab.root, done_path)
    lab.worker.enqueue_notes(lab.root, PurePosixPath("sessions/2026-12-09-0900.md"))
    await lab.drain()

    assert lab.notes.calls == []
    assert lab.text(done_path) == done
    assert lab.worker.last_error is None


async def test_recover_queues_pending_notes_and_requests(make_lab: MakeLab) -> None:
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.put(NOTE_2, _pending_note(STARTED_2))
    queued = QueuedRequest(id="api-1", text=PHRASAL_REQUEST, source="api")
    lab.put(STATE, _state_json(requests=[queued]))
    lab.notes.always["notes"] = _notes()
    lab.material.answer("plan", PLAN_PHRASAL)
    lab.material.answer("exercises", EXERCISE_SET)

    await lab.worker.recover(lab.root)
    await lab.drain()

    assert lab.meta(NOTE)["notes"] == "done"
    assert lab.meta(NOTE_2)["notes"] == "done"
    assert len(lab.notes.seen("notes")) == 2
    state = lab.state()
    assert state.requests == []
    assert state.failed == []
    assert "## Set 1" in lab.text(PHRASAL_FILE)


# ---------------------------------------------------------------- state.json


async def test_broken_state_json_is_rebuilt_and_reported(make_lab: MakeLab) -> None:
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.put(STATE, '{"version": 1, "created": [')
    lab.notes.answer("notes", _notes())

    await lab.pass_for(NOTE)

    assert lab.worker.state_rebuilt is True
    assert lab.meta(NOTE)["notes"] == "done"
    assert lab.state().deleted == []  # parses again; nothing counts as deleted


async def test_missing_state_json_is_a_rebuild_only_when_other_notes_exist(
    make_lab: MakeLab,
) -> None:
    first_use = make_lab("first-use")
    first_use.put(NOTE, _pending_note())
    first_use.notes.answer("notes", _notes())

    await first_use.pass_for(NOTE)

    assert first_use.worker.state_rebuilt is False
    assert first_use.state().created == []

    lost = make_lab("lost")
    lost.put(session_path(K_SESSIONS[0], set()), _done_note(K_SESSIONS[0]))
    lost.put(NOTE, _pending_note())
    lost.notes.answer("notes", _notes())

    await lost.pass_for(NOTE)

    assert lost.worker.state_rebuilt is True
    assert lost.state().deleted == []


async def test_state_changes_made_while_the_model_runs_are_kept(make_lab: MakeLab) -> None:
    """The service queues a request (under the shared lock) while the Notes model answers: the
    worker re-reads `state.json` under the lock before writing it, so neither change is lost."""
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.put(STATE, _state_json())
    lab.notes.answer("notes", _notes(progress={"focus": FOCUS}))
    lab.material.answer("plan", PLAN_PHRASAL)
    lab.material.answer("exercises", EXERCISE_SET)

    lab.worker.enqueue_notes(lab.root, NOTE)
    async with asyncio.timeout(TIMEOUT_S):
        await lab.notes.called.wait()
    async with lab.lock:  # as NotebookService.request_material does
        state = lab.state()
        await asyncio.sleep(0.05)  # the pass goes on meanwhile
        request = QueuedRequest(id="api-1", text=PHRASAL_REQUEST, source="api")
        lab.put(
            STATE, dump_state(state.model_copy(update={"requests": [*state.requests, request]}))
        )
    await lab.drain()

    state = lab.state()
    assert state.agent_focus == FOCUS
    queued = [request.id for request in state.requests]
    made = [created.path for created in state.created]
    assert (queued, made) in ((["api-1"], []), ([], [str(PHRASAL_FILE)]))


# ---------------------------------------------------------------- requested material


async def test_requests_from_conversation_create_material_even_with_switch_off(
    make_lab: MakeLab,
) -> None:
    lab = make_lab(auto=False)
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(requests=[PHRASAL_REQUEST]))
    lab.material.answer("plan", PLAN_PHRASAL)
    lab.material.answer("exercises", EXERCISE_SET)

    await lab.pass_for(NOTE)

    assert lab.meta(NOTE)["requests"] == [PHRASAL_REQUEST]
    assert "## Set 1" in lab.text(PHRASAL_FILE)
    state = lab.state()
    assert state.created == [
        CreatedFile(path=str(PHRASAL_FILE), kind="exercises", key="phrasal-verbs", created=TODAY)
    ]
    assert state.requests == []
    assert [item.id for item in state.items] == [f"phrasal-verbs/1/{n}" for n in range(1, 6)]
    assert {item.path for item in state.items} == {str(PHRASAL_FILE)}
    (plan,) = lab.material.seen("plan")
    assert PHRASAL_REQUEST in plan[-1].content
    (exercises,) = lab.material.seen("exercises")
    assert f"The learner asked for: {PHRASAL_REQUEST}" in exercises[-1].content


async def test_conversation_requests_wait_in_the_queue_until_made(make_lab: MakeLab) -> None:
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(requests=[PHRASAL_REQUEST]))
    lab.material.always["plan"] = ProviderError("unavailable", DOWN)

    await lab.pass_for(NOTE)

    assert lab.meta(NOTE)["notes"] == "done"
    (queued,) = lab.state().requests
    assert queued.id.startswith("id-")  # from `new_id`
    assert (queued.text, queued.source, queued.attempts) == (PHRASAL_REQUEST, "conversation", 1)
    assert queued.error is not None
    assert DOWN.rstrip(".") in queued.error
    assert lab.worker.last_error is not None
    assert DOWN.rstrip(".") in lab.worker.last_error


async def test_failed_request_moves_to_failed_after_five_attempts(make_lab: MakeLab) -> None:
    lab = make_lab()
    queued = QueuedRequest(id="api-1", text=PHRASAL_REQUEST, source="api")
    lab.put(STATE, _state_json(requests=[queued]))
    lab.material.always["plan"] = ProviderError("unavailable", DOWN)

    for attempt in range(1, MAX_REQUEST_ATTEMPTS):
        lab.worker.enqueue_requests(lab.root)
        await lab.drain()
        (waiting,) = lab.state().requests
        assert waiting.attempts == attempt
        assert waiting.error is not None
        assert DOWN.rstrip(".") in waiting.error
        assert lab.state().failed == []

    lab.worker.enqueue_requests(lab.root)
    await lab.drain()

    state = lab.state()
    assert state.requests == []
    (failed,) = state.failed
    assert (failed.id, failed.text) == ("api-1", PHRASAL_REQUEST)
    assert DOWN.rstrip(".") in failed.error
    assert len(lab.material.seen("plan")) == 5

    lab.worker.enqueue_requests(lab.root)  # a failed request costs no more tokens
    await lab.drain()

    assert len(lab.material.seen("plan")) == 5


async def test_guide_request_gets_a_free_name(make_lab: MakeLab) -> None:
    lab = make_lab()
    taken = PurePosixPath("guides/job-interviews/phrases-for-job-interviews.md")
    learners = "# My own notes on interviews\n"
    lab.put(taken, learners)
    request = "a guide with phrases for job interviews"
    lab.put(STATE, _state_json(requests=[QueuedRequest(id="api-1", text=request, source="api")]))
    lab.material.answer("plan", _plan_guide("Phrases for job interviews", "Job Interviews"))
    lab.material.answer("guide", _guide_markdown("Phrases for job interviews"))

    lab.worker.enqueue_requests(lab.root)
    await lab.drain()

    path = PurePosixPath("guides/job-interviews/phrases-for-job-interviews-2.md")
    assert lab.text(taken) == learners
    meta, body = split_front_matter(lab.text(path))
    assert meta["type"] == "guide"
    assert meta["title"] == "Phrases for job interviews"
    assert meta["request"] == request
    assert "# Phrases for job interviews" in body
    state = lab.state()
    assert state.created == [
        CreatedFile(path=str(path), kind="guide", key="phrases-for-job-interviews", created=TODAY)
    ]
    assert state.requests == []
    (guide,) = lab.material.seen("guide")
    assert f"The learner asked for: {request}" in guide[-1].content


async def test_requested_material_is_made_even_if_deleted_before(make_lab: MakeLab) -> None:
    lab = make_lab()
    deleted = CreatedFile(
        path=str(PHRASAL_FILE), kind="exercises", key="phrasal-verbs", created=EARLIER
    )
    queued = QueuedRequest(id="api-1", text=PHRASAL_REQUEST, source="api")
    lab.put(STATE, _state_json(deleted=[deleted], requests=[queued]))
    lab.material.answer("plan", PLAN_PHRASAL)
    lab.material.answer("exercises", EXERCISE_SET)

    lab.worker.enqueue_requests(lab.root)
    await lab.drain()

    assert "## Set 1" in lab.text(PHRASAL_FILE)  # asking again means they want it
    assert lab.state().requests == []
    (plan,) = lab.material.seen("plan")
    assert "phrasal-verbs" in plan[-1].content  # "the learner deleted these; avoid them"


# ---------------------------------------------------------------- automatic material


async def test_auto_material_only_when_switch_on_and_capped(make_lab: MakeLab) -> None:
    def recurring_k_and_two_new_goals(lab: Lab) -> None:
        _put_recurring_k(lab)
        lab.put(NOTE, _pending_note())
        lab.notes.answer("notes", _notes(progress={"add_goals": [EXPERIENCE, INTERVIEW]}))

    on = make_lab("on", auto=True)
    recurring_k_and_two_new_goals(on)
    on.material.answer("exercises", EXERCISE_SET)
    on.material.answer("plan", _plan_guide(EXPERIENCE))
    on.material.answer("guide", _guide_markdown(EXPERIENCE))

    await on.pass_for(NOTE)

    guide = PurePosixPath("guides/job-interviews/talk-about-my-work-experience.md")
    assert on.state().created == [
        CreatedFile(path=str(K_FILE), kind="exercises", key="k", created=TODAY),
        CreatedFile(
            path=str(guide), kind="guide", key="talk-about-my-work-experience", created=TODAY
        ),
    ]
    assert on.exists(K_FILE)
    assert on.exists(guide)
    assert [kind for kind, _ in on.material.calls] == ["exercises", "plan", "guide"]
    (exercises,) = on.material.seen("exercises")
    assert K_LABEL in exercises[-1].content
    assert "The learner asked for" not in exercises[-1].content  # request=None
    (plan,) = on.material.seen("plan")
    assert EXPERIENCE in plan[-1].content

    off = make_lab("off", auto=False)
    recurring_k_and_two_new_goals(off)

    await off.pass_for(NOTE)

    assert len(read_progress(off.text(PROGRESS)).goals) == 2
    assert off.material.calls == []
    assert off.state().created == []
    assert not off.exists(K_FILE)
    assert not off.exists(PurePosixPath("guides"))


async def test_automatic_guides_only_for_goals_new_in_this_pass(make_lab: MakeLab) -> None:
    lab = make_lab(auto=True)
    lab.put(PROGRESS, _progress_file(goals=[{"title": EXPERIENCE.lower()}]))  # typed by hand
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(progress={"add_goals": [EXPERIENCE, INTERVIEW]}))
    lab.material.answer("plan", _plan_guide(INTERVIEW))
    lab.material.answer("guide", _guide_markdown(INTERVIEW))

    await lab.pass_for(NOTE)

    titles = [goal.title for goal in read_progress(lab.text(PROGRESS)).goals]
    assert titles == [EXPERIENCE.lower(), INTERVIEW]
    (plan,) = lab.material.seen("plan")
    assert INTERVIEW in plan[-1].content
    assert [created.kind for created in lab.state().created] == ["guide"]


async def test_deleted_material_is_not_regenerated(make_lab: MakeLab) -> None:
    lab = make_lab(auto=True)
    _put_recurring_k(lab)
    lab.put(NOTE, _pending_note())
    lab.notes.always["notes"] = _notes(mistakes=[K_MISTAKE])
    lab.material.always["exercises"] = EXERCISE_SET
    made = CreatedFile(path=str(K_FILE), kind="exercises", key="k", created=TODAY)

    await lab.pass_for(NOTE)

    assert lab.state().created == [made]
    (lab.root / K_FILE).unlink()  # the learner deletes it
    lab.put(NOTE_2, _pending_note(STARTED_2))

    await lab.pass_for(NOTE_2)

    assert lab.meta(NOTE_2)["notes"] == "done"
    assert not lab.exists(K_FILE)
    state = lab.state()
    assert state.created == []
    assert state.deleted == [made]
    assert state.items == []
    assert len(lab.material.seen("exercises")) == 1


# ---------------------------------------------------------------- the learner's edits


async def test_learner_edits_survive_a_pass(make_lab: MakeLab) -> None:
    def close_g1(text: str) -> str:
        return text.replace("status: active", "status: done", 1)

    lab = make_lab(wrap=lambda store: EditOnFirstWrite(store, PROGRESS, close_g1))
    goal = {"id": "g1", "title": INTERVIEW, "status": "active", "since": EARLIER}
    lab.put(PROGRESS, _progress_file(goals=[goal]))
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(progress={"add_goals": [EXPERIENCE]}))

    await lab.pass_for(NOTE)

    store = lab.stores[lab.root]
    assert isinstance(store, EditOnFirstWrite)
    assert store.edited  # progress.md was written with write_if_unchanged
    goals = read_progress(lab.text(PROGRESS)).goals
    assert [(goal.id, goal.title, goal.status) for goal in goals] == [
        ("g1", INTERVIEW, "done"),
        ("g2", EXPERIENCE, "active"),
    ]
    assert split_front_matter(lab.text(PROGRESS))[1] == PROGRESS_BODY
    assert lab.meta(NOTE)["notes"] == "done"


async def test_learner_edits_to_the_note_survive_a_pass(make_lab: MakeLab) -> None:
    def add_mood(text: str) -> str:
        return set_keys(text, {"mood": "tired"})

    lab = make_lab(wrap=lambda store: EditOnFirstWrite(store, NOTE, add_mood))
    original = _pending_note()
    lab.put(NOTE, original)
    lab.notes.answer("notes", _notes())

    await lab.pass_for(NOTE)

    store = lab.stores[lab.root]
    assert isinstance(store, EditOnFirstWrite)
    assert store.edited
    meta = lab.meta(NOTE)
    assert meta["mood"] == "tired"
    assert meta["notes"] == "done"
    assert meta["title"] == TITLE
    assert split_front_matter(lab.text(NOTE))[1] == split_front_matter(original)[1]


async def test_broken_progress_is_left_alone_and_reported(make_lab: MakeLab) -> None:
    lab = make_lab()
    broken = "---\ngoals: [unclosed\n---\n\nMy own notes.\n"
    lab.put(PROGRESS, broken)
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(progress={"add_goals": [INTERVIEW], "focus": FOCUS}))

    await lab.pass_for(NOTE)

    assert lab.text(PROGRESS) == broken
    assert lab.meta(NOTE)["notes"] == "done"
    assert lab.worker.last_error is not None
    assert "progress.md" in lab.worker.last_error
    (messages,) = lab.notes.seen("notes")
    assert "goals: [unclosed" not in messages[-1].content  # the model sees no progress


# ---------------------------------------------------------------- exercise verdicts

PAST_KEY = "past-simple-irregular"
PAST_FILE = PurePosixPath(f"exercises/{PAST_KEY}.md")
PAST_SET = ExerciseSet(
    title="Pasado simple: verbos irregulares",
    items=[
        ExerciseItem(prompt="Yesterday I ____ (go) to the office.", answers=["went"]),
        ExerciseItem(prompt="Last summer we ____ (go) to the beach.", answers=["went"]),
        ExerciseItem(prompt="She ____ (buy) a new phone last week.", answers=["bought"]),
        ExerciseItem(prompt="They ____ (see) the film twice.", answers=["saw"]),
        ExerciseItem(prompt="I ____ (sleep) well last night.", answers=["slept"]),
    ],
)


async def test_verdicts_written_for_filled_items(make_lab: MakeLab) -> None:
    lab = make_lab()
    text, records = append_set(None, key=PAST_KEY, exercises=PAST_SET, set_number=1, today=EARLIER)
    filled = text.replace(
        "1. Yesterday I ____ (go) to the office.\n", "1. Yesterday I went (go) to the office.\n"
    ).replace(
        "2. Last summer we ____ (go) to the beach.\n", "2. Last summer we goed (go) to the beach.\n"
    )
    lab.put(PAST_FILE, filled)
    created = CreatedFile(path=str(PAST_FILE), kind="exercises", key=PAST_KEY, created=EARLIER)
    lab.put(STATE, _state_json(created=[created], items=records))
    lab.put(NOTE, _pending_note())
    wrong = {"item": f"{PAST_KEY}/1/2", "correct": False, "explanation": "irregular past of go"}
    lab.notes.answer("notes", _notes(verdicts=[wrong]), _notes())

    await lab.pass_for(NOTE)

    expected = write_verdicts(
        filled,
        [
            (FilledItem(records[0], "went"), Verdict(records[0].id, correct=True, explanation="")),
            (
                FilledItem(records[1], "goed"),
                Verdict(records[1].id, correct=False, explanation="irregular past of go"),
            ),
        ],
    )
    assert lab.text(PAST_FILE) == expected
    assert "1. Yesterday I went (go) to the office.\n   ✓\n" in expected
    assert (
        "2. Last summer we goed (go) to the beach.\n   ✗ went: irregular past of go\n" in expected
    )
    assert [item.verdict for item in lab.state().items] == ["right", "wrong", None, None, None]
    (first,) = lab.notes.seen("notes")
    assert f"{PAST_KEY}/1/2 |" in first[-1].content  # only what the code could not match
    assert f"{PAST_KEY}/1/1 |" not in first[-1].content

    lab.put(NOTE_2, _pending_note(STARTED_2))  # the next conversation
    await lab.pass_for(NOTE_2)

    _, second = lab.notes.seen("notes")
    assert f"{PAST_KEY}/1/" not in second[-1].content  # nothing left to check
    assert lab.text(PAST_FILE) == expected
    assert [item.verdict for item in lab.state().items] == ["right", "wrong", None, None, None]


# ---------------------------------------------------------------- giving way to conversations


async def test_worker_waits_for_open_conversation_on_same_provider(make_lab: MakeLab) -> None:
    lab = make_lab("same")
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes())
    lab.gate.opened(ENV)

    lab.worker.enqueue_notes(lab.root, NOTE)
    drained = asyncio.create_task(lab.worker.drain())
    try:
        async with asyncio.timeout(TIMEOUT_S):
            await lab.gate.waiting.wait()
        await asyncio.sleep(0.05)

        assert lab.notes.calls == []
        assert not drained.done()

        lab.gate.closed(ENV)
        async with asyncio.timeout(TIMEOUT_S):
            await drained
    finally:
        drained.cancel()

    assert len(lab.notes.calls) == 1
    assert lab.meta(NOTE)["notes"] == "done"

    elsewhere = make_lab("elsewhere", notes_provider=CLOUD)
    elsewhere.put(NOTE, _pending_note())
    elsewhere.notes.answer("notes", _notes())
    elsewhere.gate.opened(ENV)

    await elsewhere.pass_for(NOTE)  # at once, while the conversation is still open

    assert elsewhere.gate.busy(ENV)
    assert elsewhere.meta(NOTE)["notes"] == "done"
    assert ("wait", CLOUD) in elsewhere.events


async def test_gate_is_awaited_before_every_model_call(make_lab: MakeLab) -> None:
    lab = make_lab(notes_provider=CLOUD)
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", "oops", _notes(requests=[PHRASAL_REQUEST]))
    lab.material.answer("plan", PLAN_PHRASAL)
    lab.material.answer("exercises", EXERCISE_SET)

    await lab.pass_for(NOTE)

    provider = {NOTES_MODEL: CLOUD, MATERIAL_MODEL: ENV}
    calls = [index for index, (what, _) in enumerate(lab.events) if what == "call"]
    assert [lab.events[index][1] for index in calls] == [
        NOTES_MODEL,
        NOTES_MODEL,
        MATERIAL_MODEL,
        MATERIAL_MODEL,
    ]
    for index in calls:
        model = lab.events[index][1]
        assert index > 0
        assert lab.events[index - 1] == ("wait", provider[model])


# ---------------------------------------------------------------- keys


async def test_no_key_in_note_or_state(make_lab: MakeLab, caplog: pytest.LogCaptureFixture) -> None:
    caplog.set_level(logging.DEBUG)
    leaky = f"The provider refused the request: invalid api key {KEY}"
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    queued = QueuedRequest(id="api-1", text=PHRASAL_REQUEST, source="api")
    lab.put(STATE, _state_json(requests=[queued]))
    lab.notes.always["notes"] = ProviderError("bad_request", leaky)
    lab.material.always["plan"] = ProviderError("bad_request", leaky)

    await lab.pass_for(NOTE)

    note = lab.text(NOTE)
    assert KEY not in note
    assert lab.meta(NOTE)["notes_error"] is not None
    assert lab.worker.last_error is not None
    assert KEY not in lab.worker.last_error

    lab.worker.enqueue_requests(lab.root)
    await lab.drain()

    (waiting,) = lab.state().requests
    assert waiting.error is not None
    assert KEY not in lab.text(STATE)
    assert lab.worker.last_error is not None
    assert KEY not in lab.worker.last_error
    assert KEY not in caplog.text


# ================================================================ audit
#
# The spec's anti-goals and the inputs most likely to bite: the learner working in the folder
# while a model writes, model answers that validate but are degenerate, folders that refuse a
# write, shutdown in the middle of a pass, and how far a failing provider can make it go.

K_SET = ExerciseSet.model_validate_json(EXERCISE_SET)
PAST_CREATED = CreatedFile(path=str(PAST_FILE), kind="exercises", key=PAST_KEY, created=EARLIER)
GOED = "2. Last summer we goed (go) to the beach.\n"
WRONG_GOED: dict[str, object] = {
    "item": f"{PAST_KEY}/1/2",
    "correct": False,
    "explanation": "irregular past of go",
}


def _past_filled() -> tuple[str, list[ExerciseItemRecord]]:
    """`exercises/past-simple-irregular.md` with item 1 filled right and item 2 wrong."""
    text, records = append_set(None, key=PAST_KEY, exercises=PAST_SET, set_number=1, today=EARLIER)
    filled = text.replace(
        "1. Yesterday I ____ (go) to the office.\n", "1. Yesterday I went (go) to the office.\n"
    ).replace("2. Last summer we ____ (go) to the beach.\n", GOED)
    return filled, records


async def _settled(done: Callable[[], bool], within: float = 1.0) -> None:
    """Waits until `done()`, for at most `within` seconds: work the worker may still be finishing
    after it was cancelled has no event to wait on."""
    for _ in range(int(within / 0.01)):
        if done():
            return
        await asyncio.sleep(0.01)


def _children(folder: Path) -> list[Path]:
    return sorted(folder.iterdir())


# ---------------------------------------------------------------- the queue and the loop


async def test_recover_leaves_done_notes_alone(make_lab: MakeLab) -> None:
    lab = make_lab()
    done_path = session_path(K_SESSIONS[0], set())
    done = _done_note(K_SESSIONS[0])
    lab.put(done_path, done)
    lab.put(STATE, _state_json())  # nothing queued

    await lab.worker.recover(lab.root)
    await lab.drain()

    assert lab.notes.calls == []
    assert lab.material.calls == []
    assert lab.text(done_path) == done


async def test_a_job_that_crashes_does_not_stop_the_next(
    make_lab: MakeLab, tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    lab = make_lab(wrap=lambda store: Unreadable(store) if store.root.name == "gone" else store)
    gone = tmp_path / "gone"
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes())

    lab.worker.enqueue_requests(gone)
    await lab.drain()

    assert lab.worker.last_error is not None
    assert "Input/output error" in lab.worker.last_error
    assert lab.worker.last_error.endswith("error.")
    assert "could not finish a job" in caplog.text

    lab.worker.enqueue_requests(gone)  # it fails again...
    lab.worker.enqueue_notes(lab.root, NOTE)  # ...and the next job still runs
    await lab.drain()

    assert lab.meta(NOTE)["notes"] == "done"
    assert not lab.task.done()


async def test_a_request_queued_while_material_is_made_gets_made_too(make_lab: MakeLab) -> None:
    """The service queues a request while the worker is working through the queue: the job
    already running does not see it, so the queue must not swallow the new job as a
    duplicate."""
    lab = make_lab()
    first = QueuedRequest(id="api-1", text=PHRASAL_REQUEST, source="api")
    lab.put(STATE, _state_json(requests=[first]))

    async def learner_asks_again() -> None:
        async with lab.lock:  # as NotebookService.request_material does
            state = lab.state()
            later = QueuedRequest(id="api-2", text="a guide on small talk", source="api")
            lab.put(
                STATE, dump_state(state.model_copy(update={"requests": [*state.requests, later]}))
            )
        lab.worker.enqueue_requests(lab.root)

    lab.material.during["exercises"] = learner_asks_again
    lab.material.answer("plan", PLAN_PHRASAL, _plan_guide("Small talk", "Conversation"))
    lab.material.answer("exercises", EXERCISE_SET)
    lab.material.answer("guide", _guide_markdown("Small talk"))

    lab.worker.enqueue_requests(lab.root)
    await lab.drain()

    state = lab.state()
    assert state.requests == []
    assert [created.key for created in state.created] == ["phrasal-verbs", "small-talk"]


# ---------------------------------------------------------------- shutdown in the middle


async def test_shutdown_during_the_notes_call_leaves_every_file_as_it_was(
    make_lab: MakeLab,
) -> None:
    lab = make_lab()
    original = _pending_note()
    lab.put(NOTE, original)
    lab.notes.during["notes"] = asyncio.Event().wait  # the model is still writing
    lab.notes.answer("notes", _notes(progress={"focus": FOCUS}, requests=[PHRASAL_REQUEST]))

    lab.worker.enqueue_notes(lab.root, NOTE)
    async with asyncio.timeout(TIMEOUT_S):
        await lab.notes.called.wait()
    lab.task.cancel()  # NotebookService.aclose()
    with pytest.raises(asyncio.CancelledError):
        await lab.task

    assert lab.text(NOTE) == original  # still pending: the next start takes it again
    assert not lab.exists(PROGRESS)
    assert not lab.exists(STATE)


async def test_shutdown_while_a_pass_writes_its_results_loses_no_request(
    make_lab: MakeLab,
) -> None:
    """Once the note says `notes: done`, nothing will ever read its requests again: they must be
    in `state.json` by then (or the note must stay pending). Same for the focus the agent wrote:
    if `state.json` does not record it, the agent takes it for the learner's from then on."""
    lab = make_lab(wrap=lambda store: HeldAfterWrite(store, PROGRESS))
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(progress={"focus": FOCUS}, requests=[PHRASAL_REQUEST]))

    lab.worker.enqueue_notes(lab.root, NOTE)
    async with asyncio.timeout(TIMEOUT_S):
        await lab.notes.called.wait()
    store = lab.stores[lab.root]
    assert isinstance(store, HeldAfterWrite)
    async with asyncio.timeout(TIMEOUT_S):
        await store.reached.wait()
    lab.task.cancel()  # NotebookService.aclose()
    with pytest.raises(asyncio.CancelledError):
        await lab.task
    store.release.set()  # a write that goes on past the cancel may finish now

    def queued() -> list[str]:
        state = lab.state() if lab.exists(STATE) else NotebookState()
        return [request.text for request in state.requests]

    await _settled(lambda: PHRASAL_REQUEST in queued())

    if lab.meta(NOTE)["notes"] == "done":
        assert queued() == [PHRASAL_REQUEST]
    if read_progress(lab.text(PROGRESS)).focus == FOCUS:
        assert lab.exists(STATE)
        assert lab.state().agent_focus == FOCUS


# ---------------------------------------------------------------- the learner, meanwhile


@pytest.mark.parametrize("learner", ["deletes", "breaks"])
async def test_a_note_deleted_or_broken_meanwhile_is_left_as_the_learner_left_it(
    make_lab: MakeLab, learner: str
) -> None:
    lab = make_lab()
    original = _pending_note()
    lab.put(NOTE, original)
    broken = original.replace("level: B1", "level: [B1", 1)
    assert broken != original

    def act() -> None:
        if learner == "deletes":
            (lab.root / NOTE).unlink()
        else:
            lab.put(NOTE, broken)

    lab.notes.during["notes"] = _meanwhile(act)
    lab.notes.answer("notes", _notes(progress={"focus": FOCUS}))

    await lab.pass_for(NOTE)

    if learner == "deletes":
        assert not lab.exists(NOTE)  # never written again
    else:
        assert lab.text(NOTE) == broken


@pytest.mark.parametrize("learner", ["deletes", "marks-done"])
async def test_a_failed_pass_leaves_a_note_deleted_or_closed_meanwhile(
    make_lab: MakeLab, learner: str
) -> None:
    lab = make_lab()
    original = _pending_note()
    lab.put(NOTE, original)
    closed = set_keys(original, {"notes": "done"})

    def act() -> None:
        if learner == "deletes":
            (lab.root / NOTE).unlink()
        else:
            lab.put(NOTE, closed)

    lab.notes.during["notes"] = _meanwhile(act)
    lab.notes.always["notes"] = ProviderError("unavailable", DOWN)

    await lab.pass_for(NOTE)

    if learner == "deletes":
        assert not lab.exists(NOTE)
    else:
        assert lab.text(NOTE) == closed  # no notes_error, no attempt added
    assert lab.worker.last_error is not None  # the failure is still reported


async def test_progress_broken_meanwhile_is_left_alone_and_reported(make_lab: MakeLab) -> None:
    lab = make_lab(auto=True)
    goal = {"id": "g1", "title": INTERVIEW, "status": "active", "since": EARLIER}
    lab.put(PROGRESS, _progress_file(goals=[goal]))
    broken = "---\ngoals: [unclosed\n---\n\nMy own notes.\n"
    lab.put(NOTE, _pending_note())
    lab.notes.during["notes"] = _meanwhile(lambda: lab.put(PROGRESS, broken))
    lab.notes.answer("notes", _notes(progress={"add_goals": [EXPERIENCE], "focus": FOCUS}))

    await lab.pass_for(NOTE)

    assert lab.text(PROGRESS) == broken
    assert lab.meta(NOTE)["notes"] == "done"
    assert lab.worker.last_error is not None
    assert "progress.md" in lab.worker.last_error
    assert lab.worker.last_error.endswith("left it alone.")
    assert lab.state().agent_focus is None  # the agent wrote nothing
    assert lab.material.calls == []  # no goal was added, so no goal guide


async def test_an_exercise_file_deleted_meanwhile_gets_no_verdicts(make_lab: MakeLab) -> None:
    lab = make_lab()
    filled, records = _past_filled()
    lab.put(PAST_FILE, filled)
    lab.put(STATE, _state_json(created=[PAST_CREATED], items=records))
    lab.put(NOTE, _pending_note())
    lab.notes.during["notes"] = _meanwhile(lambda: (lab.root / PAST_FILE).unlink())
    lab.notes.answer("notes", _notes(verdicts=[WRONG_GOED]))

    await lab.pass_for(NOTE)

    assert not lab.exists(PAST_FILE)
    state = lab.state()
    assert state.items == []
    assert state.created == []
    assert state.deleted == [PAST_CREATED]


async def test_an_exercise_file_gone_between_listing_and_reading_is_skipped(
    make_lab: MakeLab,
) -> None:
    lab = make_lab(wrap=lambda store: GoneOnFirstRead(store, PAST_FILE))
    filled, records = _past_filled()
    lab.put(PAST_FILE, filled)
    lab.put(STATE, _state_json(created=[PAST_CREATED], items=records))
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(verdicts=[WRONG_GOED]))

    await lab.pass_for(NOTE)

    assert lab.meta(NOTE)["notes"] == "done"
    (messages,) = lab.notes.seen("notes")
    assert f"{PAST_KEY}/1/" not in messages[-1].content  # nothing to check: it is gone
    assert not lab.exists(PAST_FILE)
    assert lab.state().deleted == [PAST_CREATED]


@pytest.mark.parametrize("now_reads", ["went", "____"], ids=["corrected", "cleared"])
async def test_no_verdict_for_an_answer_the_learner_changed_meanwhile(
    make_lab: MakeLab, now_reads: str
) -> None:
    """The learner fixes (or clears) their answer while the Notes model judges the old one: the
    old verdict no longer applies, so it is neither written under the new answer nor recorded
    (a recorded verdict means the item is never checked again)."""
    lab = make_lab()
    filled, records = _past_filled()
    lab.put(PAST_FILE, filled)
    lab.put(STATE, _state_json(created=[PAST_CREATED], items=records))
    lab.put(NOTE, _pending_note())
    changed = filled.replace(GOED, f"2. Last summer we {now_reads} (go) to the beach.\n")
    lab.notes.during["notes"] = _meanwhile(lambda: lab.put(PAST_FILE, changed))
    lab.notes.answer("notes", _notes(verdicts=[WRONG_GOED]))

    await lab.pass_for(NOTE)

    text = lab.text(PAST_FILE)
    assert "1. Yesterday I went (go) to the office.\n   ✓\n" in text  # unchanged: still marked
    assert "✗" not in text
    assert lab.state().items[1].verdict != "wrong"


async def test_verdicts_only_for_items_waiting_for_one(make_lab: MakeLab) -> None:
    """The model may judge items it was not asked about: unknown ids, an item the code already
    matched, an item still blank. Only the items sent to it count."""
    lab = make_lab()
    filled, records = _past_filled()
    lab.put(PAST_FILE, filled)
    lab.put(STATE, _state_json(created=[PAST_CREATED], items=records))
    lab.put(NOTE, _pending_note())
    stray = [
        {"item": "nope/1/1", "correct": False, "explanation": "?"},
        {"item": "../../x", "correct": True},
        {"item": f"{PAST_KEY}/1/1", "correct": False, "explanation": "the model disagrees"},
        {"item": f"{PAST_KEY}/1/3", "correct": True},
    ]
    lab.notes.answer("notes", _notes(verdicts=stray), _notes())

    await lab.pass_for(NOTE)

    text = lab.text(PAST_FILE)
    assert text.count("   ✓\n") == 1  # item 1, by the code
    assert "✗" not in text
    assert [item.verdict for item in lab.state().items] == ["right", None, None, None, None]

    lab.put(NOTE_2, _pending_note(STARTED_2))
    await lab.pass_for(NOTE_2)

    _, second = lab.notes.seen("notes")
    assert f"{PAST_KEY}/1/2 |" in second[-1].content  # still waiting for its verdict


async def test_requested_set_is_not_forced_into_a_file_the_learner_keeps_saving(
    make_lab: MakeLab,
) -> None:
    lab = make_lab(wrap=lambda store: AlwaysSaving(store, lambda path: path == PHRASAL_FILE))
    learners = "# My phrasal verbs\n\n1. I get ____ at seven.\n"
    lab.put(PHRASAL_FILE, learners)
    queued = QueuedRequest(id="api-1", text=PHRASAL_REQUEST, source="api")
    lab.put(STATE, _state_json(requests=[queued]))
    lab.material.answer("plan", PLAN_PHRASAL)
    lab.material.answer("exercises", EXERCISE_SET)

    lab.worker.enqueue_requests(lab.root)
    await lab.drain()

    assert lab.text(PHRASAL_FILE).rstrip("\n") == learners.rstrip("\n")  # only their saves
    state = lab.state()
    (waiting,) = state.requests
    assert waiting.attempts == 1
    assert waiting.error is not None
    assert str(PHRASAL_FILE) in waiting.error
    assert state.created == []
    assert state.items == []


async def test_a_note_that_cannot_be_completed_is_not_passed_again_and_again(
    make_lab: MakeLab,
) -> None:
    """Two notes whose guarded writes never land (a sync tool rewriting every file it syncs, a
    mount whose stamps never match): each pass "succeeds" yet leaves its note pending, and must
    not hand the turn to the other note forever. Each note gets at most `RUN_ATTEMPTS` passes."""
    lab = make_lab(
        wrap=lambda store: AlwaysSaving(
            store, lambda path: path.parent == PurePosixPath("sessions")
        )
    )
    lab.put(NOTE, _pending_note())
    lab.put(NOTE_2, _pending_note(STARTED_2))
    lab.notes.answer("notes", *[_notes()] * 4 * RUN_ATTEMPTS)  # then it fails, which stops it

    lab.worker.enqueue_notes(lab.root, NOTE)
    await lab.drain()

    assert lab.meta(NOTE)["notes"] == "pending"  # never written over the learner's saves
    assert lab.meta(NOTE_2)["notes"] == "pending"
    assert len(lab.notes.calls) <= 2 * RUN_ATTEMPTS


async def test_an_automatic_set_is_not_written_into_a_file_deleted_meanwhile(
    make_lab: MakeLab,
) -> None:
    """`exercises/k.md` has every item answered, so `k` gets a new set; the learner deletes the
    file while the Material model writes it. The set must not bring the file back."""
    lab = make_lab(auto=True)
    _put_recurring_k(lab)
    text, records = append_set(None, key="k", exercises=K_SET, set_number=1, today=EARLIER)
    answered = [record.model_copy(update={"verdict": "right"}) for record in records]
    made = CreatedFile(path=str(K_FILE), kind="exercises", key="k", created=EARLIER)
    lab.put(K_FILE, text)
    lab.put(STATE, _state_json(created=[made], items=answered))
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes())
    lab.material.answer("exercises", EXERCISE_SET)
    lab.material.during["exercises"] = _meanwhile(lambda: (lab.root / K_FILE).unlink())

    await lab.pass_for(NOTE)

    assert len(lab.material.seen("exercises")) == 1  # it was due a set
    assert not lab.exists(K_FILE)
    state = lab.state()
    assert state.deleted == [made]
    assert state.created == []
    assert state.items == []


# ---------------------------------------------------------------- folders that refuse a write


@pytest.mark.parametrize(
    "blocked",
    ["exercises-outside", "guides-outside", "exercises-read-only"],
)
async def test_a_request_whose_folder_refuses_the_write_fails_like_any_other(
    make_lab: MakeLab, tmp_path: Path, blocked: str
) -> None:
    """Nothing is written outside the folder; the request counts a failed attempt (so it ends in
    the failed list instead of costing tokens forever) and the next request is still made."""
    lab = make_lab()
    outside = tmp_path / "outside"
    outside.mkdir()
    folder, how = blocked.split("-", 1)
    target = lab.root / folder
    if how == "outside":
        target.symlink_to(outside, target_is_directory=True)
    else:
        if os.geteuid() == 0:
            pytest.skip("root writes into read-only folders")
        target.mkdir()
        target.chmod(0o555)
    exercises = QueuedRequest(id="ex", text=PHRASAL_REQUEST, source="api")
    guide = QueuedRequest(id="guide", text="a guide on small talk", source="api")
    plan_guide = _plan_guide("Small talk", "Conversation")
    first, second = (exercises, guide) if folder == "exercises" else (guide, exercises)
    plans = (PLAN_PHRASAL, plan_guide) if folder == "exercises" else (plan_guide, PLAN_PHRASAL)
    lab.put(STATE, _state_json(requests=[first, second]))
    lab.material.answer("plan", *plans)
    lab.material.answer("exercises", EXERCISE_SET)
    lab.material.answer("guide", _guide_markdown("Small talk"))

    try:
        lab.worker.enqueue_requests(lab.root)
        await lab.drain()
    finally:
        if how != "outside":
            target.chmod(0o755)

    assert _children(outside) == []
    state = lab.state()
    assert [(request.id, request.attempts) for request in state.requests] == [(first.id, 1)]
    assert state.requests[0].error
    assert [created.key for created in state.created] == [
        "small-talk" if second is guide else "phrasal-verbs"
    ]


async def test_a_guide_with_no_free_name_left_is_a_failed_request(make_lab: MakeLab) -> None:
    lab = make_lab()
    folder = lab.root / "guides" / "job-interviews"
    folder.mkdir(parents=True)
    names = ["phrases.md", *(f"phrases-{number}.md" for number in range(2, 100))]
    for name in names:
        (folder / name).write_text("mine\n", encoding="utf-8")
    queued = QueuedRequest(id="api-1", text="a guide with phrases", source="api")
    lab.put(STATE, _state_json(requests=[queued]))
    lab.material.answer("plan", _plan_guide("Phrases"))
    lab.material.answer("guide", _guide_markdown("Phrases"))

    lab.worker.enqueue_requests(lab.root)
    await lab.drain()

    assert sorted(path.name for path in folder.iterdir()) == sorted(names)
    assert all((folder / name).read_text(encoding="utf-8") == "mine\n" for name in names)
    state = lab.state()
    (waiting,) = state.requests
    assert waiting.attempts == 1
    assert waiting.error is not None
    assert "guides/job-interviews/phrases.md" in waiting.error
    assert state.created == []


async def test_model_names_never_lead_outside_the_folder(make_lab: MakeLab, tmp_path: Path) -> None:
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    escape: dict[str, object] = {"key": "../../escape", "label": "x", "examples": []}
    lab.notes.answer(
        "notes",
        _notes(topic="../../etc", mistakes=[escape], requests=["some exercises", "a guide"]),
    )
    lab.material.answer(
        "plan",
        json.dumps({"kind": "exercises", "title": "../../../tmp/evil", "key": "../../../evil"}),
        json.dumps(
            {"kind": "guide", "title": "../../passwd", "category": "../../..", "outline": []}
        ),
    )
    lab.material.answer("exercises", EXERCISE_SET)
    lab.material.answer("guide", _guide_markdown("passwd"))

    await lab.pass_for(NOTE)

    assert _children(tmp_path) == [lab.root]
    meta = lab.meta(NOTE)
    assert meta["topic"] == "etc"
    assert meta["mistakes"] == [{"key": "escape", "label": "x", "examples": []}]
    state = lab.state()
    assert state.requests == []
    paths = [created.path for created in state.created]
    assert paths[0] == "exercises/evil.md"
    assert paths[1].startswith("guides/")
    assert paths[1].endswith("/passwd.md")
    for path in paths:
        assert (lab.root / path).resolve().is_relative_to(lab.root.resolve())


# ---------------------------------------------------------------- giving way, keys, logs


async def test_material_waits_for_a_conversation_on_its_provider(make_lab: MakeLab) -> None:
    lab = make_lab(notes_provider=CLOUD)  # Material stays on the environment's provider
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(requests=[PHRASAL_REQUEST]))
    lab.material.answer("plan", PLAN_PHRASAL)
    lab.material.answer("exercises", EXERCISE_SET)
    lab.gate.opened(ENV)

    lab.worker.enqueue_notes(lab.root, NOTE)
    drained = asyncio.create_task(lab.worker.drain())
    try:
        async with asyncio.timeout(TIMEOUT_S):
            await lab.gate.waiting.wait()
        assert lab.meta(NOTE)["notes"] == "done"  # Notes went ahead on the other provider
        assert lab.material.calls == []

        lab.gate.closed(ENV)
        async with asyncio.timeout(TIMEOUT_S):
            await drained
    finally:
        drained.cancel()

    assert "## Set 1" in lab.text(PHRASAL_FILE)


async def test_moving_notes_to_another_provider_ends_the_wait(make_lab: MakeLab) -> None:
    """Spec: "The learner keeps control: moving Notes or Material to another provider in Settings
    removes the wait." A Notes job already waiting for the conversation's provider goes ahead
    on the provider the learner moved Notes to."""
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes())
    lab.gate.opened(ENV)

    lab.worker.enqueue_notes(lab.root, NOTE)
    async with asyncio.timeout(TIMEOUT_S):
        await lab.gate.waiting.wait()
    # The learner moves Notes in Settings (PUT /v1/llm/tasks/notes).
    await lab.llm.assign_task("notes", TaskInput(provider_id=CLOUD, model=NOTES_MODEL))
    assert (await lab.llm.task_model("notes")).task.provider_id == CLOUD
    try:
        async with asyncio.timeout(2.0):
            await lab.worker.drain()
    finally:
        lab.gate.closed(ENV)  # lets a worker still waiting go, whatever happened

    assert lab.meta(NOTE)["notes"] == "done"
    assert lab.gate.busy(ENV) is False
    assert ("wait", CLOUD) in lab.events


async def test_an_error_from_a_provider_without_a_key_is_kept_as_it_was(
    make_lab: MakeLab,
) -> None:
    lab = make_lab(notes_provider=LOCAL)
    lab.put(NOTE, _pending_note())
    message = "The provider could not be reached at http://localhost:11434."
    lab.notes.always["notes"] = ProviderError("connection", message)

    await lab.pass_for(NOTE)

    assert lab.meta(NOTE)["notes_error"] == message  # nothing to redact, nothing mangled


async def test_failures_are_logged_with_what_they_concern(
    make_lab: MakeLab, caplog: pytest.LogCaptureFixture
) -> None:
    """Spec, "Status and errors": the api logs every failure with the file it concerns."""
    caplog.set_level(logging.WARNING, logger="vt_api.services.notebook_worker")
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.notes.always["notes"] = ProviderError("unavailable", DOWN)

    await lab.pass_for(NOTE)

    assert any(str(NOTE) in record.getMessage() for record in caplog.records)

    caplog.clear()
    queued = QueuedRequest(id="api-1", text=PHRASAL_REQUEST, source="api")
    lab.put(STATE, _state_json(requests=[queued]))
    lab.material.always["plan"] = ProviderError("unavailable", DOWN)
    lab.worker.enqueue_requests(lab.root)
    await lab.drain()

    assert any(
        PHRASAL_REQUEST in record.getMessage() or "api-1" in record.getMessage()
        for record in caplog.records
    )


async def test_each_request_counts_only_its_own_failures(make_lab: MakeLab) -> None:
    lab = make_lab()
    first = QueuedRequest(id="api-1", text="a guide on small talk", source="api")
    second = QueuedRequest(
        id="api-2", text=PHRASAL_REQUEST, source="api", attempts=2, error="Earlier."
    )
    lab.put(STATE, _state_json(requests=[first, second]))
    lab.material.answer("plan", ProviderError("unavailable", DOWN), PLAN_PHRASAL)
    lab.material.answer("exercises", EXERCISE_SET)

    lab.worker.enqueue_requests(lab.root)
    await lab.drain()

    state = lab.state()
    (waiting,) = state.requests
    assert (waiting.id, waiting.attempts) == ("api-1", 1)
    assert [created.key for created in state.created] == ["phrasal-verbs"]
    assert state.failed == []


# ---------------------------------------------------------------- automatic material


async def test_automatic_exercises_stop_at_the_cap(make_lab: MakeLab) -> None:
    lab = make_lab(auto=True)
    _put_recurring(lab, "a", "b", "c")
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes())
    lab.material.always["exercises"] = EXERCISE_SET

    await lab.pass_for(NOTE)

    assert [created.key for created in lab.state().created] == ["a", "b"]
    assert not lab.exists(PurePosixPath("exercises/c.md"))
    assert len(lab.material.seen("exercises")) == AUTO_ITEMS_PER_CONVERSATION


async def test_a_failed_automatic_item_is_not_queued_and_the_next_one_runs(
    make_lab: MakeLab, caplog: pytest.LogCaptureFixture
) -> None:
    caplog.set_level(logging.DEBUG)
    lab = make_lab(auto=True)
    _put_recurring(lab, "j", "k")
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes())
    leaky = f"The provider refused the request: invalid api key {KEY}"
    lab.material.answer("exercises", ProviderError("bad_request", leaky), EXERCISE_SET)

    await lab.pass_for(NOTE)

    state = lab.state()
    assert [created.key for created in state.created] == ["k"]
    assert not lab.exists(PurePosixPath("exercises/j.md"))
    assert state.requests == []
    assert state.failed == []
    assert KEY not in caplog.text
    assert KEY not in lab.text(STATE)


async def test_failing_automatic_items_still_count_toward_the_cap(make_lab: MakeLab) -> None:
    """Spec: the code "runs at most 2 automatic items per conversation". With a Material model
    that never gives a valid set, a learner with many recurring mistakes must not pay for a
    try (and its retry) on every one of them after each conversation."""
    lab = make_lab(auto=True)
    _put_recurring(lab, "a", "b", "c", "d")
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes())
    lab.material.always["exercises"] = "Sorry, I cannot write exercises."

    await lab.pass_for(NOTE)

    assert lab.state().created == []
    assert len(lab.material.seen("exercises")) <= 2 * AUTO_ITEMS_PER_CONVERSATION


async def test_no_new_set_while_the_last_one_is_unfinished(make_lab: MakeLab) -> None:
    lab = make_lab(auto=True)
    _put_recurring_k(lab)
    text, records = append_set(None, key="k", exercises=K_SET, set_number=1, today=EARLIER)
    one_answered = [records[0].model_copy(update={"verdict": "right"}), *records[1:]]
    made = CreatedFile(path=str(K_FILE), kind="exercises", key="k", created=EARLIER)
    lab.put(K_FILE, text)
    lab.put(STATE, _state_json(created=[made], items=one_answered))
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes())

    await lab.pass_for(NOTE)

    assert lab.material.calls == []
    assert lab.text(K_FILE) == text


async def test_a_goal_guide_the_learner_deleted_is_not_made_again_when_the_goal_returns(
    make_lab: MakeLab,
) -> None:
    lab = make_lab(auto=True)
    deleted = CreatedFile(
        path="guides/job-interviews/hold-a-job-interview-in-english.md",
        kind="guide",
        key="hold-a-job-interview-in-english",
        created=EARLIER,
    )
    lab.put(STATE, _state_json(deleted=[deleted]))
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(progress={"add_goals": [INTERVIEW, EXPERIENCE]}))
    lab.material.answer("plan", _plan_guide(EXPERIENCE))
    lab.material.answer("guide", _guide_markdown(EXPERIENCE))

    await lab.pass_for(NOTE)

    (plan,) = lab.material.seen("plan")
    assert EXPERIENCE in plan[-1].content
    assert [created.key for created in lab.state().created] == ["talk-about-my-work-experience"]
    assert not lab.exists(PurePosixPath(deleted.path))


async def test_a_failed_goal_guide_does_not_stop_the_next(make_lab: MakeLab) -> None:
    lab = make_lab(auto=True)
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(progress={"add_goals": [INTERVIEW, EXPERIENCE]}))
    lab.material.answer("plan", ProviderError("unavailable", DOWN), _plan_guide(EXPERIENCE))
    lab.material.answer("guide", _guide_markdown(EXPERIENCE))

    await lab.pass_for(NOTE)

    state = lab.state()
    assert [created.key for created in state.created] == ["talk-about-my-work-experience"]
    assert state.requests == []  # automatic items are not queued


# ---------------------------------------------------------------- degenerate answers


async def test_a_blank_title_is_never_written(make_lab: MakeLab) -> None:
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(title="   "), _notes())

    await lab.pass_for(NOTE)

    title = lab.meta(NOTE).get("title")
    assert isinstance(title, str)
    assert title.strip()


async def test_a_mistake_listed_ten_times_is_written_once(make_lab: MakeLab) -> None:
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    spellings = ["Past simple irregular", "past-simple-irregular", "PAST SIMPLE IRREGULAR"]
    same = [
        {"key": spellings[index % 3], "label": PAST_LABEL, "examples": [SAID]}
        for index in range(10)
    ]
    lab.notes.answer("notes", _notes(mistakes=same))

    await lab.pass_for(NOTE)

    mistakes = lab.meta(NOTE)["mistakes"]
    assert isinstance(mistakes, list)
    assert [mistake["key"] for mistake in mistakes] == [PAST_KEY]


async def test_a_long_request_from_a_conversation_is_trimmed_like_one_from_settings(
    make_lab: MakeLab,
) -> None:
    """Global Constraints: a material request text has 1 to 500 characters, trimmed. The API
    refuses longer ones; a model can still return one."""
    opening = "Exercises on phrasal verbs, please:"
    long = opening + " turn up," * 600
    assert len(long) > 5_000
    lab = make_lab()
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(requests=[long]))
    lab.material.always["plan"] = ProviderError("unavailable", DOWN)  # it stays queued

    await lab.pass_for(NOTE)

    (queued,) = lab.state().requests
    assert 1 <= len(queued.text) <= 500
    assert queued.text.startswith(opening)
    (plan,) = lab.material.seen("plan")
    assert long not in plan[-1].content


async def test_model_text_cannot_add_headings_or_items_to_an_exercise_file(
    make_lab: MakeLab,
) -> None:
    """Exercise titles and answers are model text: a line break in them must not start a `## Set`
    heading or an item line, which would shift the set numbers and hide the real items from the
    checks."""
    injected = "\n\n## Set 9 · 2026-01-01\n\n2. fake ____"
    sneaky = json.dumps(
        {
            "title": f"Phrasal verbs{injected}",
            "items": [
                {
                    "prompt": f"Can you ____ the music down? ({number})",
                    "answers": [f"turn{injected}"],
                }
                for number in range(1, 6)
            ],
        }
    )
    lab = make_lab()
    queued = QueuedRequest(id="api-1", text=PHRASAL_REQUEST, source="api")
    lab.put(STATE, _state_json(requests=[queued]))
    lab.material.answer("plan", PLAN_PHRASAL)
    lab.material.answer("exercises", sneaky)

    lab.worker.enqueue_requests(lab.root)
    await lab.drain()

    _, body = split_front_matter(lab.text(PHRASAL_FILE))
    lines = body.splitlines()
    assert [line for line in lines if line.startswith("## ")] == [f"## Set 1 · {TODAY}"]
    assert [line.split(".")[0] for line in lines if line[:1].isdigit()] == ["1", "2", "3", "4", "5"]
