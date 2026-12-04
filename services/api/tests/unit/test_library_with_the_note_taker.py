"""The library and the note-taker on one folder at once (spec: "Concurrency and the agent's
records", "Exercises in reading mode": "A verdict is never written twice"; plan: Task 4).

The library's writes (an edit, "Check answers", a rename) and the note-taker's (a check job, a
Notes pass) meet on the same files. These run both for real, wired as `build_container` wires
them: one provider gate, one `state.json` lock and one read cache shared by the notebook
service, the worker and the library, on a temp folder. The Notes model is scripted: it tells the
Notes prompt from the check prompt, and `during[kind]` runs what the learner does in the app
while the model is still writing its answer.
"""

import asyncio
import itertools
import json
from collections.abc import AsyncIterator, Awaitable, Callable, Sequence
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta, timezone
from pathlib import Path, PurePosixPath
from typing import Literal

import pytest
from pydantic import SecretStr

from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.domain.llm import ChatMessage, ProviderConfig, ProviderError, environment_config
from vt_api.domain.notebook.exercises import ExerciseItem, ExerciseSet, append_set
from vt_api.domain.notebook.frontmatter import split_front_matter
from vt_api.domain.notebook.session import SessionRecord, render_session_note
from vt_api.domain.notebook.state import ExerciseItemRecord, NotebookState, dump_state, parse_state
from vt_api.ports.llm import ChatModel
from vt_api.ports.notebook import Stamp
from vt_api.services.folder_cache import FolderCache
from vt_api.services.learner import LearnerService
from vt_api.services.library import LibraryConflictError, LibraryService
from vt_api.services.llm import LlmService
from vt_api.services.notebook import NotebookService
from vt_api.services.notebook_worker import NotebookWorker
from vt_api.services.provider_gate import ProviderGate
from vt_api.teacher import prompts
from vt_contracts.learner import LearnerProfile
from vt_contracts.library import FileWrite, LibraryFile, MoveRequest
from vt_contracts.notebook import NotebookSettings

BUENOS_AIRES = timezone(timedelta(hours=-3))
NOW = datetime(2026, 12, 2, 12, 0, tzinfo=BUENOS_AIRES)
STARTED = datetime(2026, 12, 2, 11, 30, 12, tzinfo=BUENOS_AIRES)
TIMEOUT_S = 10.0
"""Long enough never to fire on a working note-taker; a broken one fails instead of hanging."""

STATE = PurePosixPath(".tutor/state.json")
EXERCISES = "exercises/past-simple-irregular.md"
KEY = "past-simple-irregular"
PAST_SIMPLE = ExerciseSet(
    title="Irregular past simple",
    items=[
        ExerciseItem(prompt="Yesterday I ____ to the cinema.", answers=["went"]),
        ExerciseItem(prompt="She ____ a cake last week.", answers=["made"]),
        ExerciseItem(prompt="We ____ the film twice.", answers=["saw"]),
        ExerciseItem(prompt="They ____ home late.", answers=["came"]),
        ExerciseItem(prompt="He ____ his keys.", answers=["lost"]),
    ],
)
WENT = ("1. Yesterday I ____ to the cinema.", "1. Yesterday I Went to the cinema.")
"""Item 1, right: an exact match the code grades."""
MAKED = ("2. She ____ a cake last week.", "2. She maked a cake last week.")
"""Item 2, wrong: the model's to judge."""
SAW = ("3. We ____ the film twice.", "3. We saw the film twice.")
WRONG_MAKED = {"item": f"{KEY}/1/2", "correct": False, "explanation": "irregular past of make"}

NOTE = "sessions/2026-12-02-1130.md"
TITLE = "Practising a job interview"
LEARNER_LINE = "\nMy own line, typed in the app.\n"
REQUEST = "Exercises on phrasal verbs"


# ---------------------------------------------------------------- the scripted Notes model

type Kind = Literal["notes", "check", "material"]

_NOTES_START = prompts.NOTES.template.split(" for an English learner")[0]
_CHECK_START = prompts.CHECK.template.split(" (CEFR")[0]


def _kind(messages: Sequence[ChatMessage]) -> Kind:
    system = messages[0].content
    if system.startswith(_NOTES_START):
        return "notes"
    if system.startswith(_CHECK_START):
        return "check"
    return "material"


@dataclass
class ScriptedModel:
    """Answers each kind of prompt from its script, in order; unscripted calls fail as a
    provider would. `during[kind]` is awaited once, in the next call of that kind, before it
    answers."""

    scripts: dict[Kind, list[str]] = field(default_factory=dict)
    calls: list[Kind] = field(default_factory=list)
    during: dict[Kind, Callable[[], Awaitable[object]]] = field(default_factory=dict)

    def answer(self, kind: Kind, *answers: str) -> None:
        self.scripts.setdefault(kind, []).extend(answers)

    async def stream(
        self, messages: Sequence[ChatMessage], *, max_tokens: int | None = None
    ) -> AsyncIterator[str]:
        kind = _kind(messages)
        self.calls.append(kind)
        await asyncio.sleep(0)
        if (meanwhile := self.during.pop(kind, None)) is not None:
            await meanwhile()
        queued = self.scripts.get(kind)
        if not queued:
            raise ProviderError("unavailable", f"Nothing scripted for {kind}.")
        yield queued.pop(0)

    async def list_models(self) -> list[str]:
        return ["m"]


class NoSavedLlm:
    async def load(self) -> None:
        return None

    async def save(self, settings: object) -> None:
        raise AssertionError("never saved here")

    async def clear(self) -> None:
        raise AssertionError("never cleared here")


class NoSavedProfile:
    async def load(self) -> LearnerProfile | None:
        return None

    async def save(self, profile: LearnerProfile) -> None:
        raise AssertionError("never saved here")


class MemorySettings:
    async def load(self) -> NotebookSettings | None:
        return None

    async def save(self, settings: NotebookSettings) -> None:
        raise AssertionError("never saved here")


@dataclass
class WriteGates:
    """Where `HeldWrite` holds the first guarded write, and the events that hold and free it."""

    held: PurePosixPath | None = None
    reached: asyncio.Event = field(default_factory=asyncio.Event)
    release: asyncio.Event = field(default_factory=asyncio.Event)


class HeldWrite(LocalFolderStore):
    """The local folder, where the first guarded write to `held` waits (before it compares
    stamps) until the test lets it go: the instant between the note-taker reading a note and
    writing it back."""

    def __init__(self, root: Path, gates: WriteGates) -> None:
        super().__init__(root)
        self._gates = gates

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        if path == self._gates.held and not self._gates.reached.is_set():
            self._gates.reached.set()
            await self._gates.release.wait()
        return await super().write_if_unchanged(path, text, expected)


# ---------------------------------------------------------------- the wiring


@dataclass
class Desk:
    """One learning folder, the running note-taker and the library over it."""

    root: Path
    worker: NotebookWorker
    library: LibraryService
    model: ScriptedModel
    gates: WriteGates

    async def drain(self) -> None:
        async with asyncio.timeout(TIMEOUT_S):
            await self.worker.drain()

    def put(self, path: str | PurePosixPath, text: str) -> Path:
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")
        return target

    def text(self, path: str | PurePosixPath) -> str:
        return (self.root / path).read_text(encoding="utf-8")

    def state(self) -> NotebookState:
        return parse_state(self.text(STATE))


@pytest.fixture
async def desk(tmp_path: Path) -> AsyncIterator[Desk]:
    root = tmp_path / "notes"
    (root / "sessions").mkdir(parents=True)
    model = ScriptedModel()
    gates = WriteGates()

    def chat_models(provider: ProviderConfig) -> ChatModel:
        return model

    llm = LlmService(
        repository=NoSavedLlm(),
        chat_models=chat_models,
        environment=environment_config(
            kind="openai_compatible", base_url="http://llm/v1", model="m", api_key=SecretStr("")
        ),
    )
    learner = LearnerService(
        repository=NoSavedProfile(),
        environment=LearnerProfile(level="B1", explanations="native"),
        native_language="es",
    )

    def folders(folder: Path) -> LocalFolderStore:
        return HeldWrite(folder, gates)

    async def auto_material() -> bool:
        return False

    gate = ProviderGate()
    state_lock = asyncio.Lock()
    cache = FolderCache()
    ids = itertools.count(1)
    worker = NotebookWorker(
        llm=llm,
        learner=learner,
        folders=folders,
        gate=gate,
        auto_material=auto_material,
        now=lambda: NOW,
        new_id=lambda: f"id-{next(ids)}",
        state_lock=state_lock,
        cache=cache,
    )
    notebook = NotebookService(
        repository=MemorySettings(),
        folders=folders,
        default_folder=root,
        worker=worker,
        gate=gate,
        now=lambda: NOW,
        state_lock=state_lock,
        cache=cache,
    )
    library = LibraryService(notebook=notebook, worker=worker, cache=cache, now=lambda: NOW)
    task = asyncio.create_task(worker.run())
    try:
        yield Desk(root, worker, library, model, gates)
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)


# ---------------------------------------------------------------- helpers


def _exercises(desk: Desk, *answers: tuple[str, str]) -> tuple[str, list[ExerciseItemRecord]]:
    text, records = append_set(
        None, key=KEY, exercises=PAST_SIMPLE, set_number=1, today=date(2026, 12, 1)
    )
    for blank, filled in answers:
        text = text.replace(blank, filled)
    desk.put(EXERCISES, text)
    desk.put(STATE, dump_state(NotebookState(items=records)))
    return text, records


def _verdict_lines(text: str) -> list[str]:
    return [line.strip()[0] for line in text.splitlines() if line.strip()[:1] in {"✓", "✗"}]


def _under(text: str, item: str) -> str:
    """The line right after `item`'s line."""
    lines = text.splitlines()
    return lines[lines.index(item) + 1].strip()


def _check_answer(*verdicts: dict[str, object]) -> str:
    return json.dumps({"verdicts": list(verdicts)}, ensure_ascii=False)


def _notes_answer(*, requests: Sequence[str] = ()) -> str:
    return json.dumps(
        {
            "title": TITLE,
            "summary": "Habló de una entrevista de trabajo.",
            "topic": "Job interview",
            "mistakes": [],
            "vocabulary": [],
            "progress": {},
            "verdicts": [],
            "requests": list(requests),
        },
        ensure_ascii=False,
    )


def _pending_note() -> str:
    record = SessionRecord(started=STARTED, level="B1", conversation_model="Ollama · gemma")
    record.learner("t1", "Yesterday I goed to an interview.", "text")
    record.tutor("t1", "That sounds exciting! How did it go?", interrupted=False)
    return render_session_note(record, STARTED + timedelta(minutes=20))


# ---------------------------------------------------------------- "Check answers" and check jobs


async def test_check_while_a_check_job_waits_for_the_model_writes_each_verdict_once(
    desk: Desk,
) -> None:
    """A check job is waiting for the model (it already matched item 1 exactly and sent item 2)
    when the learner presses "Check answers": the library writes item 1's verdict at once. The
    job's own verdict for item 1 is then dropped, item 2 gets the model's, and the second job
    the press queued finds nothing left to ask."""
    _exercises(desk, WENT, MAKED)
    pressed: list[LibraryFile] = []

    async def press() -> None:
        pressed.append(await desk.library.check(EXERCISES))

    desk.model.during["check"] = press
    desk.model.answer("check", _check_answer(WRONG_MAKED))

    desk.worker.enqueue_check(desk.root, PurePosixPath(EXERCISES))
    await desk.drain()

    text = desk.text(EXERCISES)
    assert _verdict_lines(text) == ["✓", "✗"]
    assert _under(text, WENT[1]) == "✓"
    assert _under(text, MAKED[1]).startswith("✗ made")
    assert [item.verdict for item in desk.state().items] == ["right", "wrong", None, None, None]
    assert desk.model.calls == ["check"]
    assert [item.verdict for item in pressed[0].items] == ["right", None, None, None, None]
    assert pressed[0].checking is True
    assert desk.worker.check_error(desk.root, PurePosixPath(EXERCISES)) is None
    assert desk.worker.checking(desk.root) == frozenset()


async def test_an_answer_filled_and_checked_while_the_model_judges_is_kept(desk: Desk) -> None:
    """While the model judges item 2, the learner fills item 3 in reading mode (a guarded write
    over the version read) and checks it: its answer and its verdict survive the job's write."""
    _exercises(desk, WENT, MAKED)

    async def fill_and_check() -> None:
        view = await desk.library.file(EXERCISES)
        await desk.library.write(
            FileWrite(path=EXERCISES, text=view.text.replace(*SAW), version=view.version)
        )
        await desk.library.check(EXERCISES)

    desk.model.during["check"] = fill_and_check
    desk.model.answer("check", _check_answer(WRONG_MAKED))

    await desk.library.check(EXERCISES)
    await desk.drain()

    text = desk.text(EXERCISES)
    assert _verdict_lines(text) == ["✓", "✗", "✓"]
    assert _under(text, WENT[1]) == "✓"
    assert _under(text, MAKED[1]).startswith("✗ made")
    assert _under(text, SAW[1]) == "✓"
    assert [item.verdict for item in desk.state().items] == ["right", "wrong", "right", None, None]
    assert desk.model.calls == ["check"]


async def test_two_presses_while_the_model_judges_ask_it_once_more_at_most(desk: Desk) -> None:
    """Pressing "Check answers" again and again while a check is pending queues one more job at
    most, and no verdict is written twice."""
    _exercises(desk, WENT, MAKED)

    async def press_twice() -> None:
        await desk.library.check(EXERCISES)
        await desk.library.check(EXERCISES)

    desk.model.during["check"] = press_twice
    desk.model.answer("check", _check_answer(WRONG_MAKED))

    await desk.library.check(EXERCISES)
    await desk.drain()

    assert _verdict_lines(desk.text(EXERCISES)) == ["✓", "✗"]
    assert desk.model.calls == ["check"]


# ---------------------------------------------------------------- edits and the Notes pass


async def test_saving_a_note_the_notes_pass_completed_meanwhile_is_a_conflict(
    desk: Desk,
) -> None:
    """The learner opened the session note while the note-taker was writing its notes; their
    save (over the version they read) arrives after the pass completed the note: 409 with the
    completed note, and the note-taker's work is not overwritten."""
    desk.put(NOTE, _pending_note())
    opened: list[LibraryFile] = []

    async def open_the_note() -> None:
        opened.append(await desk.library.file(NOTE))

    desk.model.during["notes"] = open_the_note
    desk.model.answer("notes", _notes_answer())

    desk.worker.enqueue_notes(desk.root, PurePosixPath(NOTE))
    await desk.drain()
    completed = desk.text(NOTE)
    assert split_front_matter(completed)[0]["notes"] == "done"

    with pytest.raises(LibraryConflictError) as conflict:
        await desk.library.write(
            FileWrite(path=NOTE, text=opened[0].text + LEARNER_LINE, version=opened[0].version)
        )

    assert desk.text(NOTE) == completed
    current = conflict.value.current
    assert current is not None
    assert (current.text, current.notes_pending, current.title) == (completed, False, TITLE)
    assert opened[0].notes_pending is True


async def test_an_edit_saved_while_the_notes_pass_writes_is_kept(desk: Desk) -> None:
    """The learner's save lands in the instant between the note-taker reading the note and
    writing it back: the note-taker's write sees the new stamp, reads the note again and
    completes the learner's version. The learner's next save, over the version it got back,
    is then the 409 (the note changed), never a silent overwrite."""
    desk.put(NOTE, _pending_note())
    desk.gates.held = PurePosixPath(NOTE)
    desk.model.answer("notes", _notes_answer())
    read = await desk.library.file(NOTE)

    desk.worker.enqueue_notes(desk.root, PurePosixPath(NOTE))
    async with asyncio.timeout(TIMEOUT_S):
        await desk.gates.reached.wait()
    saved = await desk.library.write(
        FileWrite(path=NOTE, text=read.text + LEARNER_LINE, version=read.version)
    )
    desk.gates.release.set()
    await desk.drain()

    final = desk.text(NOTE)
    meta, body = split_front_matter(final)
    assert (meta["notes"], meta["title"]) == ("done", TITLE)
    assert body.endswith(LEARNER_LINE)
    with pytest.raises(LibraryConflictError) as conflict:
        await desk.library.write(FileWrite(path=NOTE, text="# Mine\n", version=saved.version))
    assert conflict.value.current is not None
    assert conflict.value.current.text == final
    assert desk.text(NOTE) == final


async def test_renaming_a_session_note_while_its_notes_are_written(desk: Desk) -> None:
    """The learner renames the session note (within `sessions/`) while the Notes model writes:
    the note under its new name ends up completed, and the conversation's material request is
    queued once, not once per pass."""
    desk.put(NOTE, _pending_note())
    renamed = "sessions/2026-12-02-1130 interview.md"

    async def rename() -> None:
        await desk.library.move(MoveRequest(source=NOTE, target=renamed))

    desk.model.during["notes"] = rename
    desk.model.answer("notes", _notes_answer(requests=[REQUEST]), _notes_answer(requests=[REQUEST]))

    desk.worker.enqueue_notes(desk.root, PurePosixPath(NOTE))
    await desk.drain()

    assert not (desk.root / NOTE).exists()
    assert split_front_matter(desk.text(renamed))[0]["notes"] == "done"
    state = desk.state()
    asked = [request.text for request in state.requests] + [failed.text for failed in state.failed]
    assert asked.count(REQUEST) == 1, asked
