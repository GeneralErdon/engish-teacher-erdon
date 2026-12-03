"""The note-taker's check jobs (spec "Exercises in reading mode", "The note-taker: check jobs").

"Check answers" on an exercise file queues a check job: `enqueue_check(root, path)`. The job
reads that file's filled, unjudged items, writes the exact matches itself, and asks the Notes
task about the rest with the short check prompt: the same provider gate, the same output budget
and one parse retry as the Notes pass. Verdicts are written only while the item still holds the
answer judged and no verdict line follows it, whoever wrote it, so a check job and a Notes pass
never write one twice. `checking(root)` lists the paths with a check queued or running;
`check_error(root, path)` keeps a failure until that path's next check starts, and a failure
also sets `last_error`.

How these tests drive it (as `test_notebook_worker.py` does, with fakes adapted from there): a
real folder in a temp dir, the real `LlmService` over scripted chat models that tell the Notes
prompt from the check prompt, the real gate (logged), a fixed clock and fixed ids. `run()` runs
for the whole test; `drain()` returns once the worker is idle.
"""

import asyncio
import itertools
import json
import logging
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
from vt_api.domain.notebook.frontmatter import split_front_matter
from vt_api.domain.notebook.paths import session_path
from vt_api.domain.notebook.session import SessionRecord, render_session_note
from vt_api.domain.notebook.state import (
    CreatedFile,
    ExerciseItemRecord,
    NotebookState,
    dump_state,
    parse_state,
)
from vt_api.ports.llm import ChatModel
from vt_api.ports.notebook import FileText, FolderStore, FolderUnavailableError, Stamp
from vt_api.services.learner import LearnerService
from vt_api.services.llm import LlmService
from vt_api.services.notebook_worker import NOTES_MAX_TOKENS, NotebookWorker
from vt_api.services.provider_gate import ProviderGate
from vt_api.teacher import prompts
from vt_contracts.learner import LearnerProfile
from vt_contracts.llm import ENVIRONMENT_PROVIDER_ID

# Built, not literals: secret scanners flag key-like literals.
KEY = "fake" * 3 + "3456"
"""The environment provider's key: Notes and Material run on it unless a test moves Notes."""
CLOUD_KEY = "fake" * 3 + "7890"

ENV = ENVIRONMENT_PROVIDER_ID
CLOUD = "cloud"
"""An `anthropic` provider: output budgets are sent there."""
CONVERSATION_MODEL = "gemma-3-4b-it-q4"
NOTES_MODEL = "notes-model"
MATERIAL_MODEL = "material-model"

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
PROFILE = LearnerProfile(level="B1", explanations="native")
"""The environment's profile (the learner never saved one), explanations in Spanish."""

BUENOS_AIRES = timezone(timedelta(hours=-3))
NOW = datetime(2026, 12, 1, 16, 0, tzinfo=BUENOS_AIRES)
"""The fixed clock."""
EARLIER = date(2026, 11, 25)
STARTED = datetime(2026, 12, 1, 15, 30, 12, tzinfo=BUENOS_AIRES)

NOTE = session_path(STARTED, set())
STATE = PurePosixPath(".tutor/state.json")
TIMEOUT_S = 10.0
"""Long enough never to fire on a working worker; a broken one fails instead of hanging."""

TITLE = "Practising a job interview"
SUMMARY = "Habló de una entrevista de trabajo y practicó el pasado."
DOWN = "The provider failed (HTTP 503): overloaded."
NO_JSON = "The answer has no JSON object."
LEAKY = f"The provider refused the request: invalid api key {KEY}"
REDACTED = "The provider refused the request: invalid api key [API key]"
ERROR_MAX = 300
"""The longest error the note-taker keeps (project 2)."""
REFUSED: dict[Literal["read", "written"], str] = {
    "read": "Input/output error",
    "written": "Permission denied",
}
BROKEN_STATE = '{"created": ['
"""`state.json` cut short (a sync tool, an editor): not JSON, so its records are lost."""
FOCUS = "Pasado simple de los verbos irregulares."
REQUEST = "Exercises on phrasal verbs"

# ---------------------------------------------------------------- exercise files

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
PAST_CREATED = CreatedFile(path=str(PAST_FILE), kind="exercises", key=PAST_KEY, created=EARLIER)
WENT_BLANK = "1. Yesterday I ____ (go) to the office.\n"
WENT = "1. Yesterday I went (go) to the office.\n"
GOED_BLANK = "2. Last summer we ____ (go) to the beach.\n"
GOED = "2. Last summer we goed (go) to the beach.\n"
BOUGHT_BLANK = "3. She ____ (buy) a new phone last week.\n"
BOUGHT = "3. She Bought (buy) a new phone last week.\n"
"""Right, with a capital: an exact match all the same."""
GO_WHY = "irregular past of go"
WRONG_GOED: dict[str, object] = {"item": f"{PAST_KEY}/1/2", "correct": False, "explanation": GO_WHY}
GOED_LINE = f"{PAST_KEY}/1/2 | Last summer we ____ (go) to the beach. | went | goed"
"""Item 2 as the model reads it."""
SEEN = ("4. They ____ (see) the film twice.\n", "4. They seen (see) the film twice.\n")
SEE_WHY = "irregular past of see"
WRONG_SEEN: dict[str, object] = {
    "item": f"{PAST_KEY}/1/4",
    "correct": False,
    "explanation": SEE_WHY,
}
HAD_SEEN = ("4. They ____ (see) the film twice.\n", "4. They had seen (see) the film twice.\n")
"""Not an accepted answer, but right in context: the model's to say."""
SOLUTION = "   > [!success]- Solution\n"

PHRASAL_KEY = "phrasal-verbs"
PHRASAL_FILE = PurePosixPath(f"exercises/{PHRASAL_KEY}.md")
PHRASAL_SET = ExerciseSet(
    title="Phrasal verbs",
    items=[
        ExerciseItem(prompt="Can you ____ the music down?", answers=["turn"]),
        ExerciseItem(prompt="I ____ up at seven every day.", answers=["get"]),
        ExerciseItem(prompt="She ____ after her little brother.", answers=["looks"]),
        ExerciseItem(prompt="We ran ____ of milk.", answers=["out"]),
        ExerciseItem(prompt="Don't give ____ now!", answers=["up"]),
    ],
)
PHRASAL_CREATED = CreatedFile(
    path=str(PHRASAL_FILE), kind="exercises", key=PHRASAL_KEY, created=EARLIER
)
TURN = ("1. Can you ____ the music down?\n", "1. Can you turn the music down?\n")
WAKE = ("2. I ____ up at seven every day.\n", "2. I wake up at seven every day.\n")
GET_WHY = "to get up: to leave your bed"
WRONG_WAKE: dict[str, object] = {
    "item": f"{PHRASAL_KEY}/1/2",
    "correct": False,
    "explanation": GET_WHY,
}


def _past_set() -> tuple[str, list[ExerciseItemRecord]]:
    return append_set(None, key=PAST_KEY, exercises=PAST_SET, set_number=1, today=EARLIER)


def _phrasal_set() -> tuple[str, list[ExerciseItemRecord]]:
    return append_set(None, key=PHRASAL_KEY, exercises=PHRASAL_SET, set_number=1, today=EARLIER)


def _right(record: ExerciseItemRecord, answer: str) -> tuple[FilledItem, Verdict]:
    return FilledItem(record, answer), Verdict(record.id, correct=True, explanation="")


def _wrong(record: ExerciseItemRecord, answer: str, why: str) -> tuple[FilledItem, Verdict]:
    return FilledItem(record, answer), Verdict(record.id, correct=False, explanation=why)


def _state_json(**fields: object) -> str:
    return dump_state(NotebookState.model_validate(fields))


def _verdicts(*verdicts: dict[str, object]) -> str:
    """A check answer."""
    return json.dumps({"verdicts": list(verdicts)}, ensure_ascii=False)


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


def _pending_note(started: datetime = STARTED) -> str:
    """The note a conversation leaves: `notes: pending`."""
    record = SessionRecord(started=started, level="B1", conversation_model="Ollama · gemma")
    record.learner("t1", "Yesterday I goed to an interview.", "text")
    record.tutor("t1", "That sounds exciting! How did it go?", interrupted=False)
    return render_session_note(record, started + timedelta(minutes=20))


def _text(messages: Sequence[ChatMessage]) -> str:
    """Everything the model reads, system and user alike."""
    return "\n".join(message.content for message in messages)


# ---------------------------------------------------------------- fakes

type Kind = Literal["notes", "check", "plan", "exercises", "guide"]
type Answer = str | ProviderError


def _start(template: Template) -> str:
    return template.template.split(" for an English learner")[0]


_PROMPTS: dict[Kind, str] = {
    "notes": _start(prompts.NOTES),
    "plan": _start(prompts.MATERIAL_PLAN),
    "exercises": _start(prompts.EXERCISES),
    "guide": _start(prompts.GUIDE),
}
"""How the other note-taker prompts start ("You take notes", "You plan study material", ...)."""


def _kind(messages: Sequence[ChatMessage]) -> Kind:
    """The prompt's kind. Any other system prompt is the check prompt: one that started like the
    Notes prompt would be taken for a Notes pass, and find no check answer scripted."""
    assert messages[0].role == "system", messages[0]
    for kind, start in _PROMPTS.items():
        if messages[0].content.startswith(start):
            return kind
    return "check"


@dataclass
class ScriptedModel:
    """One model name. Answers each kind of prompt from its script, in order, then with
    `always[kind]`; an answer that is a `ProviderError` is raised. Unscripted calls fail like a
    provider would. Every call is recorded (with the output budget it asked for, in `budgets`),
    and logged in `events` as `("call", name)`. `during[kind]` is awaited once, in the next call
    of that kind, before it answers: what the learner (or the api) does while the model writes."""

    name: str
    events: list[tuple[str, str]]
    scripts: dict[Kind, list[Answer]] = field(default_factory=dict)
    always: dict[Kind, Answer] = field(default_factory=dict)
    calls: list[tuple[Kind, list[ChatMessage]]] = field(default_factory=list)
    budgets: list[tuple[Kind, int | None]] = field(default_factory=list)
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


def _settings(notes_provider: str) -> SavedLlmSettings:
    """Notes and Material on their own models; Material always on the environment's provider."""
    return SavedLlmSettings(
        providers=(CLOUD_PROVIDER,),
        tasks={
            "notes": TaskAssignment(notes_provider, NOTES_MODEL),
            "material": TaskAssignment(ENV, MATERIAL_MODEL),
        },
    )


class NoSavedProfile:
    """The learner never saved a profile: the environment's (B1, Spanish explanations)."""

    async def load(self) -> LearnerProfile | None:
        return None

    async def save(self, profile: LearnerProfile) -> None:
        raise AssertionError("the worker never saves the profile")


async def _automatic_off() -> bool:
    return False


def _meanwhile(action: Callable[[], object]) -> Callable[[], Awaitable[None]]:
    """A `during` hook that does `action` while the model writes."""

    async def hook() -> None:
        action()

    return hook


class HeldAfterWrite(LocalFolderStore):
    """Writes `path` as asked, then holds the worker there until `release` is set: the moment
    the api's shutdown (`NotebookService.aclose`) cancels it while a check writes its verdicts."""

    def __init__(
        self, root: Path, path: PurePosixPath, reached: asyncio.Event, release: asyncio.Event
    ) -> None:
        super().__init__(root)
        self._path = path
        self._reached = reached
        self._release = release

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        written = await super().write_if_unchanged(path, text, expected)
        if path == self._path:
            self._reached.set()
            await self._release.wait()
        return written


class Refusing(LocalFolderStore):
    """A folder that refuses to read `path` (a drive that went away) or to write it (a folder
    made read-only), as the local folder reports it."""

    def __init__(
        self, root: Path, path: PurePosixPath, refused: Literal["read", "written"]
    ) -> None:
        super().__init__(root)
        self._path = path
        self._refused = refused

    def _refuse(self, path: PurePosixPath, doing: Literal["read", "written"]) -> None:
        if path == self._path and self._refused == doing:
            reason = REFUSED[doing]
            msg = f"The learning folder could not be {doing}: {reason}."
            raise FolderUnavailableError(msg, reason=reason)

    async def read(self, path: PurePosixPath) -> FileText | None:
        self._refuse(path, "read")
        return await super().read(path)

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        self._refuse(path, "written")
        return await super().write_if_unchanged(path, text, expected)


@dataclass
class Lab:
    """One learning folder and a running worker over it."""

    root: Path
    worker: NotebookWorker
    gate: WatchedGate
    events: list[tuple[str, str]]
    notes: ScriptedModel
    material: ScriptedModel
    task: asyncio.Task[None]
    """`worker.run()`: cancelling it is the api shutting down (`NotebookService.aclose`)."""
    stores: dict[Path, FolderStore]
    """The store the worker uses for each folder, once it used it."""

    async def drain(self) -> None:
        async with asyncio.timeout(TIMEOUT_S):
            await self.worker.drain()

    async def check(self, path: PurePosixPath) -> None:
        """Queue a check of `path` and wait until it is done."""
        self.worker.enqueue_check(self.root, path)
        await self.drain()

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

    def meta(self, path: PurePosixPath) -> dict[str, object]:
        return split_front_matter(self.text(path))[0]

    def state(self) -> NotebookState:
        return parse_state(self.text(STATE))

    def verdicts(self, path: PurePosixPath) -> list[str | None]:
        return [item.verdict for item in self.state().items if item.path == str(path)]


class MakeLab(Protocol):
    def __call__(
        self,
        name: str = "folder",
        *,
        notes_provider: str = ENV,
        store: Callable[[Path], FolderStore] = LocalFolderStore,
    ) -> Lab: ...


@pytest.fixture
async def make_lab(tmp_path: Path) -> AsyncIterator[MakeLab]:
    running: list[asyncio.Task[None]] = []

    def make(
        name: str = "folder",
        *,
        notes_provider: str = ENV,
        store: Callable[[Path], FolderStore] = LocalFolderStore,
    ) -> Lab:
        root = tmp_path / name
        (root / "sessions").mkdir(parents=True)
        events: list[tuple[str, str]] = []
        notes = ScriptedModel(NOTES_MODEL, events)
        material = ScriptedModel(MATERIAL_MODEL, events)
        models = {model.name: model for model in (notes, material)}

        def chat_models(provider: ProviderConfig) -> ChatModel:
            return models[provider.model]

        llm = LlmService(
            repository=SavedLlm(_settings(notes_provider)),
            chat_models=chat_models,
            environment=ENVIRONMENT,
        )
        learner = LearnerService(
            repository=NoSavedProfile(), environment=PROFILE, native_language="es"
        )
        stores: dict[Path, FolderStore] = {}

        def folders(folder: Path) -> FolderStore:
            if folder not in stores:
                stores[folder] = store(folder)
            return stores[folder]

        gate = WatchedGate(events)
        ids = itertools.count(1)
        worker = NotebookWorker(
            llm=llm,
            learner=learner,
            folders=folders,
            gate=gate,
            auto_material=_automatic_off,
            now=lambda: NOW,
            new_id=lambda: f"id-{next(ids)}",
            state_lock=asyncio.Lock(),
        )
        task = asyncio.create_task(worker.run())
        running.append(task)
        return Lab(
            root=root,
            worker=worker,
            gate=gate,
            events=events,
            notes=notes,
            material=material,
            task=task,
            stores=stores,
        )

    yield make
    for task in running:
        task.cancel()
    await asyncio.gather(*running, return_exceptions=True)


def _put_goed(lab: Lab) -> tuple[str, list[ExerciseItemRecord]]:
    """The past simple file with item 2 filled in wrong ("goed"), the rest blank, and its
    records in `state.json`."""
    text, records = _past_set()
    filled = text.replace(GOED_BLANK, GOED)
    lab.put(PAST_FILE, filled)
    lab.put(STATE, _state_json(created=[PAST_CREATED], items=records))
    return filled, records


def _put_both(lab: Lab) -> tuple[str, list[ExerciseItemRecord], str, list[ExerciseItemRecord]]:
    """Two exercise files, each with item 1 right (an exact match) and item 2 wrong."""
    past_text, past_records = _past_set()
    past = past_text.replace(WENT_BLANK, WENT).replace(GOED_BLANK, GOED)
    phrasal_text, phrasal_records = _phrasal_set()
    phrasal = phrasal_text.replace(*TURN).replace(*WAKE)
    lab.put(PAST_FILE, past)
    lab.put(PHRASAL_FILE, phrasal)
    lab.put(
        STATE,
        _state_json(
            created=[PAST_CREATED, PHRASAL_CREATED], items=[*past_records, *phrasal_records]
        ),
    )
    return past, past_records, phrasal, phrasal_records


# ---------------------------------------------------------------- the job


async def test_check_job_writes_model_verdicts(make_lab: MakeLab) -> None:
    from vt_api.teacher.notebook import check_messages

    lab = make_lab()
    filled, records = _put_goed(lab)
    lab.notes.answer("check", _verdicts(WRONG_GOED))

    await lab.check(PAST_FILE)

    expected = write_verdicts(filled, [_wrong(records[1], "goed", GO_WHY)])
    assert lab.text(PAST_FILE) == expected
    assert f"{GOED}   ✗ went: {GO_WHY}\n{SOLUTION}" in expected
    assert lab.verdicts(PAST_FILE) == [None, "wrong", None, None, None]
    assert lab.state().created == [PAST_CREATED]
    # One call, with the check prompt and only the item to judge.
    (messages,) = lab.notes.seen("check")
    assert messages == check_messages(
        profile=PROFILE, native_language="es", to_check=[FilledItem(records[1], "goed")]
    )
    assert GOED_LINE in _text(messages)
    assert lab.notes.seen("notes") == []
    assert lab.material.calls == []
    assert lab.worker.check_error(lab.root, PAST_FILE) is None
    assert lab.worker.last_error is None
    assert lab.worker.checking(lab.root) == frozenset()


async def test_check_job_writes_exact_matches_without_the_model(make_lab: MakeLab) -> None:
    """Nothing left for the model: the job writes what the code matched and asks nobody."""
    lab = make_lab()
    text, records = _past_set()
    filled = text.replace(WENT_BLANK, WENT).replace(BOUGHT_BLANK, BOUGHT)
    lab.put(PAST_FILE, filled)
    lab.put(STATE, _state_json(created=[PAST_CREATED], items=records))

    await lab.check(PAST_FILE)

    assert lab.text(PAST_FILE) == write_verdicts(
        filled, [_right(records[0], "went"), _right(records[2], "Bought")]
    )
    assert lab.verdicts(PAST_FILE) == ["right", None, "right", None, None]
    assert lab.notes.calls == []
    assert lab.material.calls == []
    assert lab.worker.check_error(lab.root, PAST_FILE) is None
    assert lab.worker.last_error is None


async def test_check_job_judges_only_its_own_file(make_lab: MakeLab) -> None:
    """Exact matches by the code and the rest by the model, in the file checked; the other
    exercise file waits for its own check (or the next Notes pass)."""
    lab = make_lab()
    past, past_records, phrasal, _ = _put_both(lab)
    lab.notes.answer("check", _verdicts(WRONG_GOED))

    await lab.check(PAST_FILE)

    assert lab.text(PAST_FILE) == write_verdicts(
        past, [_right(past_records[0], "went"), _wrong(past_records[1], "goed", GO_WHY)]
    )
    assert lab.text(PHRASAL_FILE) == phrasal
    assert lab.verdicts(PAST_FILE) == ["right", "wrong", None, None, None]
    assert lab.verdicts(PHRASAL_FILE) == [None] * 5
    (messages,) = lab.notes.seen("check")
    assert GOED_LINE in _text(messages)
    assert f"{PAST_KEY}/1/1 |" not in _text(messages)  # matched by the code
    assert f"{PHRASAL_KEY}/" not in _text(messages)


async def test_check_job_asks_the_notes_task_with_its_budget(make_lab: MakeLab) -> None:
    """The Notes model, after waiting for the Notes provider, with the Notes output budget
    (sent on the Messages API)."""
    lab = make_lab(notes_provider=CLOUD)
    _put_goed(lab)
    lab.notes.answer("check", _verdicts(WRONG_GOED))

    await lab.check(PAST_FILE)

    assert lab.notes.budgets == [("check", NOTES_MAX_TOKENS)]
    assert lab.material.calls == []
    call = lab.events.index(("call", NOTES_MODEL))
    assert call > 0
    assert lab.events[call - 1] == ("wait", CLOUD)
    assert f"   ✗ went: {GO_WHY}\n" in lab.text(PAST_FILE)


async def test_check_job_retries_bad_json_once(make_lab: MakeLab) -> None:
    lab = make_lab("retried")
    _put_goed(lab)
    lab.notes.answer("check", "oops", _verdicts(WRONG_GOED))

    await lab.check(PAST_FILE)

    assert f"{GOED}   ✗ went: {GO_WHY}\n" in lab.text(PAST_FILE)
    first, second = lab.notes.seen("check")
    assert second[: len(first)] == first
    assert second[-2] == ChatMessage("assistant", "oops")
    assert second[-1].role == "user"
    assert NO_JSON.rstrip(".") in second[-1].content
    assert lab.worker.check_error(lab.root, PAST_FILE) is None

    failing = make_lab("failing")
    filled, _ = _put_goed(failing)
    failing.notes.answer("check", "oops", "still oops")

    await failing.check(PAST_FILE)

    assert len(failing.notes.seen("check")) == 2  # one answer and its one retry, no more
    assert failing.worker.check_error(failing.root, PAST_FILE) == NO_JSON
    assert failing.text(PAST_FILE) == filled
    assert failing.verdicts(PAST_FILE) == [None] * 5


# ---------------------------------------------------------------- giving way to conversations


async def test_check_job_waits_for_an_open_conversation_on_its_provider(
    make_lab: MakeLab,
) -> None:
    lab = make_lab("same")
    _put_goed(lab)
    lab.notes.answer("check", _verdicts(WRONG_GOED))
    lab.gate.opened(ENV)

    lab.worker.enqueue_check(lab.root, PAST_FILE)
    drained = asyncio.create_task(lab.worker.drain())
    try:
        async with asyncio.timeout(TIMEOUT_S):
            await lab.gate.waiting.wait()
        await asyncio.sleep(0.05)

        assert lab.notes.calls == []
        assert not drained.done()
        assert lab.worker.checking(lab.root) == frozenset({PAST_FILE})  # still pending

        lab.gate.closed(ENV)
        async with asyncio.timeout(TIMEOUT_S):
            await drained
    finally:
        drained.cancel()

    assert len(lab.notes.seen("check")) == 1
    assert f"{GOED}   ✗ went: {GO_WHY}\n" in lab.text(PAST_FILE)
    assert lab.worker.checking(lab.root) == frozenset()

    elsewhere = make_lab("elsewhere", notes_provider=CLOUD)
    _put_goed(elsewhere)
    elsewhere.notes.answer("check", _verdicts(WRONG_GOED))
    elsewhere.gate.opened(ENV)

    await elsewhere.check(PAST_FILE)  # at once, while the conversation is still open

    assert elsewhere.gate.busy(ENV)
    assert f"{GOED}   ✗ went: {GO_WHY}\n" in elsewhere.text(PAST_FILE)
    assert ("wait", CLOUD) in elsewhere.events


# ---------------------------------------------------------------- what the file view reads


@pytest.mark.parametrize(
    ("said", "kept"),
    [
        pytest.param(DOWN, DOWN, id="ending-in-a-full-stop"),
        pytest.param(LEAKY, REDACTED, id="with-the-key"),
    ],
)
async def test_check_job_failure_is_reported_per_path(
    make_lab: MakeLab, caplog: pytest.LogCaptureFixture, said: str, kept: str
) -> None:
    caplog.set_level(logging.DEBUG)
    lab = make_lab()
    filled, _ = _put_goed(lab)
    lab.notes.answer("check", ProviderError("unavailable", said))

    await lab.check(PAST_FILE)

    assert lab.worker.check_error(lab.root, PAST_FILE) == kept
    assert lab.worker.last_error == (
        f"Answers in {PAST_FILE} could not be checked: {kept.rstrip('. ')}."
    )
    assert lab.worker.check_error(lab.root, PHRASAL_FILE) is None  # per path
    assert lab.worker.check_error(lab.root.parent / "elsewhere", PAST_FILE) is None  # per folder
    assert lab.worker.checking(lab.root) == frozenset()
    assert lab.text(PAST_FILE) == filled
    assert KEY not in caplog.text

    # The learner presses "Check answers" again: the old error goes as the check starts.
    seen: list[str | None] = []
    lab.notes.during["check"] = _meanwhile(
        lambda: seen.append(lab.worker.check_error(lab.root, PAST_FILE))
    )
    lab.notes.answer("check", _verdicts(WRONG_GOED))

    await lab.check(PAST_FILE)

    assert seen == [None]
    assert lab.worker.check_error(lab.root, PAST_FILE) is None
    assert f"{GOED}   ✗ went: {GO_WHY}\n" in lab.text(PAST_FILE)


async def test_checking_lists_queued_and_running_paths(make_lab: MakeLab) -> None:
    lab = make_lab()
    _put_both(lab)
    lab.notes.answer("check", _verdicts(WRONG_GOED), _verdicts(WRONG_WAKE))
    snapshots: list[frozenset[PurePosixPath]] = []

    async def look() -> None:  # in every check call, while the model writes
        snapshots.append(lab.worker.checking(lab.root))
        lab.notes.during["check"] = look

    lab.notes.during["check"] = look
    lab.gate.opened(ENV)  # the first check waits for the conversation to end

    assert lab.worker.checking(lab.root) == frozenset()
    lab.worker.enqueue_check(lab.root, PAST_FILE)
    lab.worker.enqueue_check(lab.root, PHRASAL_FILE)
    lab.worker.enqueue_check(lab.root, PAST_FILE)  # already queued: once

    assert lab.worker.checking(lab.root) == frozenset({PAST_FILE, PHRASAL_FILE})
    async with asyncio.timeout(TIMEOUT_S):
        await lab.gate.waiting.wait()  # the first one is running now
    assert lab.worker.checking(lab.root) == frozenset({PAST_FILE, PHRASAL_FILE})
    assert lab.worker.checking(lab.root.parent / "elsewhere") == frozenset()

    lab.gate.closed(ENV)
    await lab.drain()

    assert snapshots == [frozenset({PAST_FILE, PHRASAL_FILE}), frozenset({PHRASAL_FILE})]
    assert lab.worker.checking(lab.root) == frozenset()
    assert len(lab.notes.seen("check")) == 2
    assert lab.verdicts(PAST_FILE)[:2] == ["right", "wrong"]
    assert lab.verdicts(PHRASAL_FILE)[:2] == ["right", "wrong"]


@pytest.mark.parametrize("case", ["all-blank", "not-an-exercise-file", "deleted"])
async def test_a_check_with_nothing_to_judge_asks_no_model(make_lab: MakeLab, case: str) -> None:
    lab = make_lab()
    text, records = _past_set()
    lab.put(STATE, _state_json(created=[PAST_CREATED], items=records))
    path = PAST_FILE
    if case != "deleted":
        lab.put(PAST_FILE, text)  # every item blank
    if case == "not-an-exercise-file":  # a file of the learner's: no item recorded
        path = PurePosixPath("notes/my-own-exercises.md")
        lab.put(path, "# Mine\n\n1. Yesterday I went (go) to the office.\n")
    lab.notes.always["check"] = _verdicts(WRONG_GOED)

    await lab.check(path)

    assert lab.notes.calls == []
    assert lab.worker.check_error(lab.root, path) is None
    assert lab.worker.last_error is None
    assert lab.worker.checking(lab.root) == frozenset()
    assert (lab.root / PAST_FILE).exists() == (case != "deleted")  # never recreated


# ---------------------------------------------------------------- with the Notes pass


@pytest.mark.parametrize("order", ["check-then-notes", "notes-then-check"])
async def test_check_and_notes_pass_never_duplicate_a_verdict(
    make_lab: MakeLab, order: str
) -> None:
    """Both judge item 2, one after the other: the second finds it judged. The Notes model
    names it even when it is not asked about it."""
    lab = make_lab()
    _put_goed(lab)
    lab.put(NOTE, _pending_note())
    lab.notes.always["check"] = _verdicts(WRONG_GOED)
    lab.notes.always["notes"] = _notes(verdicts=[WRONG_GOED])
    enqueue_check = lab.worker.enqueue_check

    if order == "check-then-notes":
        enqueue_check(lab.root, PAST_FILE)
        lab.worker.enqueue_notes(lab.root, NOTE)
    else:  # the learner presses "Check answers" while the Notes model writes
        lab.notes.during["notes"] = _meanwhile(lambda: enqueue_check(lab.root, PAST_FILE))
        lab.worker.enqueue_notes(lab.root, NOTE)
    await lab.drain()

    text = lab.text(PAST_FILE)
    assert text.count("✗") == 1
    assert f"{GOED}   ✗ went: {GO_WHY}\n{SOLUTION}" in text
    assert lab.verdicts(PAST_FILE) == [None, "wrong", None, None, None]
    assert lab.meta(NOTE)["notes"] == "done"
    asked = len(lab.notes.seen("check")) + sum(
        GOED_LINE in _text(messages) for messages in lab.notes.seen("notes")
    )
    assert asked == 1  # the second did not ask about it again
    assert lab.worker.checking(lab.root) == frozenset()


async def test_a_verdict_line_already_under_an_item_counts_as_judged(make_lab: MakeLab) -> None:
    """`state.json` still waits for item 2, but the line under it is a verdict (the learner
    wrote it): neither a check job nor the Notes pass judges it again."""
    lab = make_lab()
    text, records = _past_set()
    by_hand = text.replace(GOED_BLANK, f"{GOED}   ✗ went: I knew it\n")
    lab.put(PAST_FILE, by_hand)
    lab.put(STATE, _state_json(created=[PAST_CREATED], items=records))
    lab.put(NOTE, _pending_note())
    lab.notes.always["check"] = _verdicts(WRONG_GOED)
    lab.notes.always["notes"] = _notes(verdicts=[WRONG_GOED])

    await lab.check(PAST_FILE)

    assert lab.notes.seen("check") == []
    assert lab.text(PAST_FILE) == by_hand

    await lab.pass_for(NOTE)

    (messages,) = lab.notes.seen("notes")
    assert GOED_LINE not in _text(messages)
    assert lab.text(PAST_FILE) == by_hand
    assert lab.meta(NOTE)["notes"] == "done"


async def test_notes_pass_still_judges_filled_items(make_lab: MakeLab) -> None:
    """A regression test after the verdict helpers moved to `exercise_checks`: the Notes pass
    judges the filled items of every exercise file, exact matches by the code and the rest by
    the model, and records them."""
    lab = make_lab()
    past, past_records, phrasal, phrasal_records = _put_both(lab)
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes(verdicts=[WRONG_GOED, WRONG_WAKE]))

    await lab.pass_for(NOTE)

    assert lab.text(PAST_FILE) == write_verdicts(
        past, [_right(past_records[0], "went"), _wrong(past_records[1], "goed", GO_WHY)]
    )
    assert lab.text(PHRASAL_FILE) == write_verdicts(
        phrasal, [_right(phrasal_records[0], "turn"), _wrong(phrasal_records[1], "wake", GET_WHY)]
    )
    assert lab.verdicts(PAST_FILE) == ["right", "wrong", None, None, None]
    assert lab.verdicts(PHRASAL_FILE) == ["right", "wrong", None, None, None]
    assert lab.meta(NOTE)["notes"] == "done"
    (messages,) = lab.notes.seen("notes")
    asked = _text(messages)
    assert GOED_LINE in asked
    assert f"{PHRASAL_KEY}/1/2 | I ____ up at seven every day. | get | wake" in asked
    assert f"{PAST_KEY}/1/1 |" not in asked  # matched by the code
    assert f"{PHRASAL_KEY}/1/1 |" not in asked
    assert lab.notes.seen("check") == []


# ---------------------------------------------------------------- audit: what the model answers


async def test_check_job_writes_only_verdicts_for_the_items_it_asked_about(
    make_lab: MakeLab,
) -> None:
    """The model may name items it was not asked about: the exact match the code graded (as
    wrong), an item of the other file, a blank item, an id that is no item, and the item asked
    about twice. Only the item asked about gets a verdict, and only one line."""
    lab = make_lab()
    past, past_records, phrasal, _ = _put_both(lab)
    lab.notes.answer(
        "check",
        _verdicts(
            {"item": f"{PAST_KEY}/1/1", "correct": False, "explanation": "not right"},
            WRONG_GOED,
            WRONG_WAKE,
            {"item": f"{PAST_KEY}/1/4", "correct": True, "explanation": ""},
            {"item": "nope/1/1", "correct": True, "explanation": ""},
            WRONG_GOED,
        ),
    )

    await lab.check(PAST_FILE)

    text = lab.text(PAST_FILE)
    assert text == write_verdicts(
        past, [_right(past_records[0], "went"), _wrong(past_records[1], "goed", GO_WHY)]
    )
    assert text.count("✓") == 1
    assert text.count("✗") == 1
    assert lab.text(PHRASAL_FILE) == phrasal
    assert lab.verdicts(PAST_FILE) == ["right", "wrong", None, None, None]
    assert lab.verdicts(PHRASAL_FILE) == [None] * 5
    assert lab.worker.check_error(lab.root, PAST_FILE) is None
    assert lab.worker.last_error is None


async def test_items_the_model_left_out_wait_for_the_next_check(make_lab: MakeLab) -> None:
    """The model judged item 4 (right in context, though not an accepted answer) and said
    nothing of item 2: item 2 keeps waiting, with no error, and the next check asks about it
    alone."""
    lab = make_lab()
    text, records = _past_set()
    filled = text.replace(GOED_BLANK, GOED).replace(*HAD_SEEN)
    lab.put(PAST_FILE, filled)
    lab.put(STATE, _state_json(created=[PAST_CREATED], items=records))
    lenient = {"item": f"{PAST_KEY}/1/4", "correct": True, "explanation": "also right"}
    lab.notes.answer("check", _verdicts(lenient), _verdicts(WRONG_GOED))

    await lab.check(PAST_FILE)

    had_seen = FilledItem(records[3], "had seen")
    once = write_verdicts(filled, [(had_seen, Verdict(records[3].id, True, "also right"))])
    assert lab.text(PAST_FILE) == once
    assert f"{HAD_SEEN[1]}   ✓\n" in once
    assert lab.verdicts(PAST_FILE) == [None, None, None, "right", None]
    assert lab.worker.check_error(lab.root, PAST_FILE) is None
    assert lab.worker.last_error is None
    (first,) = lab.notes.seen("check")
    assert GOED_LINE in _text(first)
    assert f"{PAST_KEY}/1/4 | They ____ (see) the film twice. | saw | had seen" in _text(first)

    await lab.check(PAST_FILE)

    assert lab.text(PAST_FILE) == write_verdicts(once, [_wrong(records[1], "goed", GO_WHY)])
    assert lab.verdicts(PAST_FILE) == [None, "wrong", None, "right", None]
    _, second = lab.notes.seen("check")
    assert GOED_LINE in _text(second)
    assert f"{PAST_KEY}/1/4 |" not in _text(second)


@pytest.mark.parametrize("model", ["fails", "judges-nothing", "answers-null"])
async def test_exact_matches_are_written_whatever_the_model_answers(
    make_lab: MakeLab, model: str
) -> None:
    """Item 1 is an exact match, item 2 needs the model. An exact match is right whatever the
    model does: it is written and recorded even when the model fails (the failure is still
    reported for the file) or judges nothing."""
    lab = make_lab()
    text, records = _past_set()
    filled = text.replace(WENT_BLANK, WENT).replace(GOED_BLANK, GOED)
    lab.put(PAST_FILE, filled)
    lab.put(STATE, _state_json(created=[PAST_CREATED], items=records))
    answers: dict[str, Answer] = {
        "fails": ProviderError("unavailable", DOWN),
        "judges-nothing": _verdicts(),
        "answers-null": '{"verdicts": null}',
    }
    lab.notes.answer("check", answers[model])

    await lab.check(PAST_FILE)

    assert lab.text(PAST_FILE) == write_verdicts(filled, [_right(records[0], "went")])
    assert lab.verdicts(PAST_FILE) == ["right", None, None, None, None]
    (messages,) = lab.notes.seen("check")
    assert GOED_LINE in _text(messages)
    failed = model == "fails"
    assert lab.worker.check_error(lab.root, PAST_FILE) == (DOWN if failed else None)
    assert (lab.worker.last_error is not None) == failed
    assert lab.worker.checking(lab.root) == frozenset()


# ---------------------------------------------------------------- audit: records lost


@pytest.mark.parametrize("state", ["missing", "broken"])
async def test_a_check_without_records_judges_nothing(make_lab: MakeLab, state: str) -> None:
    """`state.json` went missing (or broke) after the learner pressed "Check answers": no item
    of the file is recorded any more, and only recorded items can be checked. Nothing is asked
    or written, the job does not crash, and a broken `state.json` is never replaced without the
    rebuild being reported."""
    lab = make_lab()
    text, _ = _past_set()
    filled = text.replace(WENT_BLANK, WENT).replace(GOED_BLANK, GOED)
    lab.put(PAST_FILE, filled)
    if state == "broken":
        lab.put(STATE, BROKEN_STATE)
    lab.notes.always["check"] = _verdicts(WRONG_GOED)

    await lab.check(PAST_FILE)

    assert lab.notes.calls == []
    assert lab.text(PAST_FILE) == filled
    assert "could not finish a job" not in (lab.worker.last_error or "")
    assert lab.worker.checking(lab.root) == frozenset()
    if state == "broken":
        assert lab.text(STATE) == BROKEN_STATE or lab.worker.state_rebuilt


async def test_records_lost_while_the_model_judges(make_lab: MakeLab) -> None:
    """`state.json` breaks while the model judges, so the records are rebuilt away. The job
    ends without crashing, the rebuild is reported, `state.json` is valid again, and item 2
    has at most one verdict line."""
    lab = make_lab()
    filled, records = _put_goed(lab)
    lab.notes.during["check"] = _meanwhile(lambda: lab.put(STATE, BROKEN_STATE))
    lab.notes.answer("check", _verdicts(WRONG_GOED))

    await lab.check(PAST_FILE)

    assert lab.worker.last_error is None
    assert lab.worker.check_error(lab.root, PAST_FILE) is None
    assert lab.text(PAST_FILE) in {
        filled,
        write_verdicts(filled, [_wrong(records[1], "goed", GO_WHY)]),
    }
    if lab.text(STATE) != BROKEN_STATE:
        assert lab.worker.state_rebuilt
        lab.state()  # valid again


# ---------------------------------------------------------------- audit: the learner, meanwhile


@pytest.mark.parametrize("learner", ["corrects", "clears", "deletes"])
async def test_an_answer_changed_while_the_model_judges_gets_no_verdict(
    make_lab: MakeLab, learner: str
) -> None:
    """The learner fixes item 2, clears it, or deletes the file while the model judges "goed":
    that verdict no longer applies, so it is neither written nor recorded, and a deleted file is
    never brought back. A corrected answer is still checkable afterwards."""
    lab = make_lab()
    filled, records = _put_goed(lab)
    corrected = filled.replace(GOED, "2. Last summer we went (go) to the beach.\n")
    changed = {"corrects": corrected, "clears": filled.replace(GOED, GOED_BLANK)}.get(learner)

    def act() -> None:
        if changed is None:
            (lab.root / PAST_FILE).unlink()
        else:
            lab.put(PAST_FILE, changed)

    lab.notes.during["check"] = _meanwhile(act)
    lab.notes.answer("check", _verdicts(WRONG_GOED))

    await lab.check(PAST_FILE)

    if changed is None:
        assert not (lab.root / PAST_FILE).exists()
    else:
        assert lab.text(PAST_FILE) == changed
    assert lab.verdicts(PAST_FILE) == [None] * 5
    assert lab.worker.checking(lab.root) == frozenset()

    if learner == "corrects":  # "went" now: an exact match, no model needed
        await lab.check(PAST_FILE)

        assert lab.text(PAST_FILE) == write_verdicts(corrected, [_right(records[1], "went")])
        assert lab.verdicts(PAST_FILE) == [None, "right", None, None, None]
        assert len(lab.notes.seen("check")) == 1


async def test_a_check_pressed_again_while_it_runs_runs_once_more(make_lab: MakeLab) -> None:
    """The learner fills item 4 while the first check is with the model and presses "Check
    answers" again. The running check is no longer queued, so the second press is kept: it runs
    after, and asks only about item 4."""
    lab = make_lab()
    filled, records = _put_goed(lab)
    snapshots: list[frozenset[PurePosixPath]] = []

    def press_again() -> None:
        lab.put(PAST_FILE, lab.text(PAST_FILE).replace(*SEEN))
        lab.worker.enqueue_check(lab.root, PAST_FILE)
        snapshots.append(lab.worker.checking(lab.root))

    lab.notes.during["check"] = _meanwhile(press_again)
    lab.notes.answer("check", _verdicts(WRONG_GOED), _verdicts(WRONG_SEEN))

    await lab.check(PAST_FILE)

    assert snapshots == [frozenset({PAST_FILE})]
    first, second = lab.notes.seen("check")
    assert GOED_LINE in _text(first)
    assert f"{PAST_KEY}/1/4 | They ____ (see) the film twice. | saw | seen" in _text(second)
    assert GOED_LINE not in _text(second)
    assert lab.text(PAST_FILE) == write_verdicts(
        filled.replace(*SEEN),
        [_wrong(records[1], "goed", GO_WHY), _wrong(records[3], "seen", SEE_WHY)],
    )
    assert lab.verdicts(PAST_FILE) == [None, "wrong", None, "wrong", None]
    assert lab.worker.checking(lab.root) == frozenset()


# ---------------------------------------------------------------- audit: shutdown in the middle


async def test_shutdown_during_the_check_call_leaves_the_folder_as_it_was(
    make_lab: MakeLab,
) -> None:
    lab = make_lab()
    filled, _ = _put_goed(lab)
    state = lab.text(STATE)
    asked = asyncio.Event()

    async def still_writing() -> None:
        asked.set()
        await asyncio.Event().wait()

    lab.notes.during["check"] = still_writing
    lab.notes.answer("check", _verdicts(WRONG_GOED))

    lab.worker.enqueue_check(lab.root, PAST_FILE)
    async with asyncio.timeout(TIMEOUT_S):
        await asked.wait()
    lab.task.cancel()  # NotebookService.aclose()
    with pytest.raises(asyncio.CancelledError):
        await lab.task

    assert lab.text(PAST_FILE) == filled
    assert lab.text(STATE) == state


async def test_shutdown_while_a_check_writes_its_verdicts_writes_them_whole(
    make_lab: MakeLab,
) -> None:
    """The model has answered: its verdicts are written and recorded even if the api shuts down
    meanwhile, as the Notes pass's results are, before the worker lets go of the folder. Never a
    verdict line that `state.json` does not record."""
    reached, release = asyncio.Event(), asyncio.Event()
    lab = make_lab(store=lambda root: HeldAfterWrite(root, PAST_FILE, reached, release))
    filled, records = _put_goed(lab)
    lab.notes.answer("check", _verdicts(WRONG_GOED))

    lab.worker.enqueue_check(lab.root, PAST_FILE)
    async with asyncio.timeout(TIMEOUT_S):
        await reached.wait()  # the verdict line is in the file; state.json is next
    lab.task.cancel()  # NotebookService.aclose()
    release.set()  # a write that goes on past the cancel may finish now
    with pytest.raises(asyncio.CancelledError):
        await lab.task

    assert lab.text(PAST_FILE) == write_verdicts(filled, [_wrong(records[1], "goed", GO_WHY)])
    assert lab.verdicts(PAST_FILE) == [None, "wrong", None, None, None]


# ---------------------------------------------------------------- audit: what the file view reads


async def test_checking_counts_check_jobs_only(make_lab: MakeLab) -> None:
    """While a Notes pass runs (a job with a path too), no file is being checked; a check
    queued meanwhile is."""
    lab = make_lab()
    _put_goed(lab)
    lab.put(NOTE, _pending_note())
    lab.notes.answer("notes", _notes())
    lab.notes.answer("check", _verdicts(WRONG_GOED))
    snapshots: list[frozenset[PurePosixPath]] = []

    def press_check() -> None:
        snapshots.append(lab.worker.checking(lab.root))
        lab.worker.enqueue_check(lab.root, PAST_FILE)
        snapshots.append(lab.worker.checking(lab.root))

    lab.notes.during["notes"] = _meanwhile(press_check)

    await lab.pass_for(NOTE)

    assert snapshots == [frozenset(), frozenset({PAST_FILE})]
    assert lab.worker.checking(lab.root) == frozenset()
    assert lab.verdicts(PAST_FILE) == [None, "wrong", None, None, None]


async def test_a_check_stays_with_the_folder_it_was_asked_in(make_lab: MakeLab) -> None:
    """The learner presses "Check answers", then switches Settings to another folder holding a
    copy of the file before the check runs. The check belongs to the folder it was asked in:
    the new folder's file view shows no check and no error, and nothing is written there."""
    lab = make_lab("old")
    filled, records = _put_goed(lab)
    new = lab.root.parent / "new"
    copies = {path: lab.text(path) for path in (PAST_FILE, STATE)}
    for path, text in copies.items():
        (new / path).parent.mkdir(parents=True, exist_ok=True)
        (new / path).write_text(text, encoding="utf-8")
    lab.notes.answer("check", ProviderError("unavailable", DOWN), _verdicts(WRONG_GOED))
    lab.gate.opened(ENV)  # a conversation holds the check back while Settings changes

    lab.worker.enqueue_check(lab.root, PAST_FILE)
    async with asyncio.timeout(TIMEOUT_S):
        await lab.gate.waiting.wait()

    assert lab.worker.checking(lab.root) == frozenset({PAST_FILE})
    assert lab.worker.checking(new) == frozenset()

    lab.gate.closed(ENV)
    await lab.drain()

    assert lab.worker.check_error(lab.root, PAST_FILE) == DOWN
    assert lab.worker.check_error(new, PAST_FILE) is None

    await lab.check(PAST_FILE)

    assert lab.text(PAST_FILE) == write_verdicts(filled, [_wrong(records[1], "goed", GO_WHY)])
    assert lab.verdicts(PAST_FILE) == [None, "wrong", None, None, None]
    for path, text in copies.items():
        assert (new / path).read_text(encoding="utf-8") == text


@pytest.mark.parametrize("refused", ["read", "written"])
async def test_a_folder_that_refuses_the_file_is_a_failed_check(
    make_lab: MakeLab, refused: Literal["read", "written"]
) -> None:
    """The exercise file cannot be read (a drive that went away) or written (a folder made
    read-only) when the check runs. That is a failed check like a provider error: the file view
    must show why ("Could not check: <reason>"), not a check that ended with nothing."""
    lab = make_lab(store=lambda root: Refusing(root, PAST_FILE, refused))
    filled, _ = _put_goed(lab)
    lab.notes.answer("check", _verdicts(WRONG_GOED))

    await lab.check(PAST_FILE)

    error = lab.worker.check_error(lab.root, PAST_FILE)
    assert error is not None
    assert REFUSED[refused] in error
    assert lab.worker.last_error == (
        f"Answers in {PAST_FILE} could not be checked: {error.rstrip('. ')}."
    )
    assert lab.worker.checking(lab.root) == frozenset()
    assert lab.text(PAST_FILE) == filled
    assert lab.verdicts(PAST_FILE) == [None] * 5


@pytest.mark.parametrize(
    ("said", "starts"),
    [
        pytest.param(
            f"The provider refused the request: invalid x-api-key {CLOUD_KEY}",
            "The provider refused the request: invalid x-api-key [API key]",
            id="with-the-key",
        ),
        pytest.param(
            f"{CLOUD_KEY} was refused.\n\nDetails:\n" + "overloaded " * 100,
            "[API key] was refused. Details: overloaded overloaded",
            id="long-on-several-lines",
        ),
    ],
)
async def test_check_error_holds_no_key_and_stays_one_short_line(
    make_lab: MakeLab, caplog: pytest.LogCaptureFixture, said: str, starts: str
) -> None:
    """On the provider the Notes task uses (not the environment's): its key never reaches the
    file view, `last_error` or the log, and the reason fits on one line of the view."""
    caplog.set_level(logging.DEBUG)
    lab = make_lab(notes_provider=CLOUD)
    _put_goed(lab)
    lab.notes.answer("check", ProviderError("unavailable", said))

    await lab.check(PAST_FILE)

    error = lab.worker.check_error(lab.root, PAST_FILE)
    assert error is not None
    assert error.startswith(starts)
    assert len(error) <= ERROR_MAX
    assert "\n" not in error
    last = lab.worker.last_error
    assert last is not None
    assert last.startswith(f"Answers in {PAST_FILE} could not be checked: ")
    for shown in (error, last, caplog.text):
        assert CLOUD_KEY not in shown


# ---------------------------------------------------------------- audit: the Notes pass unchanged


async def test_notes_pass_records_verdicts_with_its_requests_and_focus(make_lab: MakeLab) -> None:
    """After the move to `exercise_checks`, the Notes pass still records its verdicts in the
    same `state.json` update as the requests it heard and the focus it wrote: none of them
    lost."""
    lab = make_lab()
    _put_goed(lab)
    lab.put(NOTE, _pending_note())
    lab.notes.answer(
        "notes", _notes(verdicts=[WRONG_GOED], requests=[REQUEST], progress={"focus": FOCUS})
    )

    await lab.pass_for(NOTE)  # the request then fails: the Material model has nothing scripted

    state = lab.state()
    assert lab.verdicts(PAST_FILE) == [None, "wrong", None, None, None]
    assert [request.text for request in state.requests] == [REQUEST]
    assert state.agent_focus == FOCUS
    assert state.created == [PAST_CREATED]
    assert f"{GOED}   ✗ went: {GO_WHY}\n" in lab.text(PAST_FILE)
