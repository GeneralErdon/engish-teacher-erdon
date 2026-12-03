"""The note-taker: after a conversation, the Notes pass completes its note, updates
`progress.md`, checks the exercises the learner filled in and picks up what they asked for; then
the Material task makes the requested material, and (with Automatic material on) a little more.

One job at a time, after conversations, never during a turn. Before every model call it waits
until no open conversation is using that task's provider (re-reading Settings meanwhile, so
moving the task elsewhere ends the wait). Every file is re-read just before it is written, and
only the agent's own parts change: the learner's edits always win. Once a model has answered,
its results are written even if the api is shutting down, so nothing is half applied.
"""

import asyncio
import logging
import re
from collections import Counter
from collections.abc import Awaitable, Callable, Coroutine, Sequence
from dataclasses import dataclass
from datetime import date, datetime
from functools import partial
from pathlib import Path, PurePosixPath
from typing import Any, Final, Literal, assert_never

from pydantic import BaseModel

from vt_api.domain.llm import ChatMessage, ProviderError
from vt_api.domain.notebook.answers import AnswerParseError, parse_json_answer
from vt_api.domain.notebook.exercises import (
    ExerciseSet,
    FilledItem,
    Verdict,
    append_set,
)
from vt_api.domain.notebook.frontmatter import FrontMatterError, set_keys
from vt_api.domain.notebook.guides import render_guide
from vt_api.domain.notebook.mistakes import KeyCount, key_counts, normalise_key, recurring
from vt_api.domain.notebook.paths import (
    PROGRESS_FILE,
    SESSIONS_DIR,
    STATE_FILE,
    exercises_path,
    guide_path,
    slugify,
)
from vt_api.domain.notebook.progress import (
    GOAL_TITLE_MAX,
    AgentWrote,
    BrokenProgressError,
    ProgressData,
    apply_progress,
    read_progress,
)
from vt_api.domain.notebook.session import read_session_meta, transcript_for_model
from vt_api.domain.notebook.state import (
    CreatedFile,
    ExerciseItemRecord,
    FailedRequest,
    NotebookState,
    QueuedRequest,
    dump_state,
    reconcile,
    was_deleted,
)
from vt_api.ports.notebook import (
    FolderStore,
    FolderStoreFactory,
    FolderUnavailableError,
    PathOutsideFolderError,
)
from vt_api.services.exercise_checks import filled, with_verdicts, write_verdicts_guarded
from vt_api.services.folder_cache import FolderCache
from vt_api.services.learner import LearnerService
from vt_api.services.llm import LlmService, TaskModel
from vt_api.services.notebook import read_state, sentence, session_metas
from vt_api.services.provider_gate import ProviderGate
from vt_api.teacher.notebook import (
    CheckAnswer,
    MaterialPlan,
    NotesAnswer,
    VerdictAnswer,
    check_messages,
    exercises_messages,
    guide_messages,
    notes_messages,
    plan_messages,
    retry_messages,
)
from vt_contracts.llm import LlmTask

logger = logging.getLogger(__name__)

RUN_ATTEMPTS: Final = 3
"""Notes passes per note in one api run with the same provider and model."""
MAX_REQUEST_ATTEMPTS: Final = 5
"""A material request that failed this often is moved to the failed list."""
AUTO_ITEMS_PER_CONVERSATION: Final = 2
"""Automatic items tried after one conversation, made or not."""
TRANSCRIPT_BUDGET: Final = 24_000
"""Characters of the conversation the Notes pass reads; longer ones keep both ends."""
REQUEST_MAX_CHARS: Final = 500
"""As for a request from Settings (`MaterialRequest`)."""
WRITES_GRACE_S: Final = 5.0
"""At shutdown, how long the writes of an answered pass may still take."""
NOTES_MAX_TOKENS: Final = 4096
MATERIAL_MAX_TOKENS: Final = 8192
"""Output budgets, sent only where the protocol requires one (Anthropic's Messages API, whose
adapter would otherwise cut every answer at 1024 tokens). OpenAI-protocol and Ollama servers
keep their own limits: reasoning models refuse `max_tokens`, and a small local context must not
have to fit a budget on top of the transcript."""
_BUDGETS: Final[dict[LlmTask, int]] = {
    "notes": NOTES_MAX_TOKENS,
    "material": MATERIAL_MAX_TOKENS,
}
SETTINGS_RECHECK_S: Final = 1.0
"""While waiting for a conversation's provider, how often Settings is read again."""

_ERROR_MAX: Final = 300
_MIN_REDACTED: Final = 8
_EXAMPLES_MAX: Final = 5
_SET_HEADING: Final = re.compile(r"^## Set (\d+)\b", re.MULTILINE)

type _Outcome = Literal["written", "skipped", "conflict"]
"""A guarded write: done; left alone on purpose (the file is gone, done or broken); or the
file kept changing under it."""


@dataclass(frozen=True, slots=True)
class _Notes:
    root: Path
    path: PurePosixPath


@dataclass(frozen=True, slots=True)
class _Requests:
    root: Path


@dataclass(frozen=True, slots=True)
class _Check:
    root: Path
    path: PurePosixPath


type _Job = _Notes | _Requests | _Check


class _UnusableError(Exception):
    """Nothing usable came of a step: the provider failed, its answer did not parse even after
    the retry, or the folder refused the write. `message` is safe to show and keyless."""

    def __init__(self, message: str) -> None:
        super().__init__(message)
        self.message = message


@dataclass(slots=True)
class _Made:
    """One piece of material written: what `state.json` must remember about it."""

    created: CreatedFile | None
    items: list[ExerciseItemRecord]


class NotebookWorker:
    def __init__(
        self,
        *,
        llm: LlmService,
        learner: LearnerService,
        folders: FolderStoreFactory,
        gate: ProviderGate,
        auto_material: Callable[[], Awaitable[bool]],
        now: Callable[[], datetime],
        new_id: Callable[[], str],
        state_lock: asyncio.Lock | None = None,
        cache: FolderCache | None = None,
    ) -> None:
        self._llm = llm
        self._cache = cache or FolderCache()
        self._learner = learner
        self._folders = folders
        self._gate = gate
        self._auto_material = auto_material
        self._now = now
        self._new_id = new_id
        self._state_lock = state_lock or asyncio.Lock()
        self._queue: asyncio.Queue[_Job] = asyncio.Queue()
        self._queued: set[_Job] = set()
        self._attempts: Counter[tuple[str, str, str, str]] = Counter()
        """Notes passes in this run per (folder, note, provider id, model)."""
        self.last_error: str | None = None
        self.state_rebuilt = False
        self._finishing: set[asyncio.Future[Any]] = set()
        """Writes that go on after a cancellation, kept here so they are not collected."""
        self._running: _Job | None = None
        self._check_errors: dict[tuple[Path, PurePosixPath], str] = {}
        """The last failed check per (folder, file), until that file's next check starts."""

    # ------------------------------------------------------------ the queue

    def _put(self, job: _Job) -> None:
        if job not in self._queued:
            self._queued.add(job)
            self._queue.put_nowait(job)

    def enqueue_notes(self, root: Path, path: PurePosixPath) -> None:
        self._put(_Notes(root, path))

    def enqueue_requests(self, root: Path) -> None:
        self._put(_Requests(root))

    def enqueue_check(self, root: Path, path: PurePosixPath) -> None:
        """Judge the answers filled in `path` (the learner pressed "Check answers")."""
        self._put(_Check(root, path))

    def checking(self, root: Path) -> frozenset[PurePosixPath]:
        """Files in `root` with a check queued or running."""
        jobs = [*self._queued, self._running]
        return frozenset(job.path for job in jobs if isinstance(job, _Check) and job.root == root)

    def check_error(self, root: Path, path: PurePosixPath) -> str | None:
        return self._check_errors.get((root, path))

    async def recover(self, root: Path) -> None:
        """Queue what an earlier run left: pending notes, then queued requests."""
        store = self._folders(root)
        for meta in await session_metas(store, self._cache):
            if meta.notes == "pending":
                self.enqueue_notes(root, meta.path)
        state, _ = await read_state(store)
        if state.requests:
            self.enqueue_requests(root)

    async def run(self) -> None:
        try:
            await self._run()
        except asyncio.CancelledError:
            # Shutting down: results a model already gave are still being written; let them
            # land (they are short file operations) before the api lets go of the folder.
            if self._finishing:
                await asyncio.wait(list(self._finishing), timeout=WRITES_GRACE_S)
            raise

    async def _run(self) -> None:
        while True:
            job = await self._queue.get()
            self._queued.discard(job)
            self._running = job
            try:
                match job:
                    case _Notes(root, path):
                        await self._notes_job(root, path)
                    case _Requests(root):
                        await self._requests(self._folders(root))
                    case _Check(root, path):
                        await self._check_job(root, path)
                    case _:  # pragma: no cover
                        assert_never(job)
            except asyncio.CancelledError:
                raise
            except Exception as error:  # one bad job must not stop the note-taker
                logger.exception("The note-taker could not finish a job")
                self.last_error = sentence(f"The note-taker could not finish a job: {error}")
            finally:
                self._running = None
                self._queue.task_done()

    async def drain(self) -> None:
        """Returns once every queued job, and every job they queued, is done."""
        await self._queue.join()

    # ------------------------------------------------------------ model calls

    async def _free_model(self, task: LlmTask) -> TaskModel:
        """The task's model, once no open conversation uses its provider. Settings is read
        again while waiting: moving the task to another provider ends the wait."""
        while True:
            resolved = await self._llm.task_model(task)
            try:
                async with asyncio.timeout(SETTINGS_RECHECK_S):
                    await self._gate.wait_free(resolved.task.provider_id)
            except TimeoutError:
                continue
            return resolved

    async def _stream(self, task: LlmTask, messages: Sequence[ChatMessage]) -> str:
        resolved = await self._free_model(task)
        budget = _BUDGETS.get(task) if resolved.task.config.protocol == "anthropic" else None
        try:
            chunks = resolved.model.stream(messages, max_tokens=budget)
            return "".join([chunk async for chunk in chunks])
        except ProviderError as error:
            raise _UnusableError(_safe(error.message, resolved)) from None

    async def _ask[T: BaseModel](
        self, task: LlmTask, messages: Sequence[ChatMessage], schema: type[T]
    ) -> T:
        """The answer as `schema`; one retry that says what was wrong with the first."""
        raw = await self._stream(task, messages)
        try:
            return parse_json_answer(raw, schema)
        except AnswerParseError as error:
            retry = retry_messages(messages, raw, str(error))
        raw = await self._stream(task, retry)
        try:
            return parse_json_answer(raw, schema)
        except AnswerParseError as error:
            raise _UnusableError(" ".join(str(error).split())[:_ERROR_MAX]) from None

    # ------------------------------------------------------------ files and state

    async def _guarded(
        self, store: FolderStore, path: PurePosixPath, apply: Callable[[str | None], str | None]
    ) -> _Outcome:
        """Read, change, write only if nobody wrote in between (once more if someone did).
        `apply` returning `None` means "leave the file alone"."""
        for _ in range(2):
            read = await store.read(path)
            text = apply(read.text if read else None)
            if text is None:
                return "skipped"
            if await store.write_if_unchanged(path, text, read.stamp if read else None):
                return "written"
        logger.warning("%s kept changing while the note-taker wrote it; left alone", path)
        return "conflict"

    async def _change_state(
        self, store: FolderStore, change: Callable[[NotebookState], NotebookState]
    ) -> NotebookState:
        """Apply `change` to `state.json` as it is now, under the lock the service shares."""
        async with self._state_lock:
            state, broken = await read_state(store)
            if broken:
                self.state_rebuilt = True
            state = reconcile(state, await _existing(store))
            changed = change(state)
            await store.write(STATE_FILE, dump_state(changed))
            return changed

    async def _current_state(self, store: FolderStore, note: PurePosixPath) -> NotebookState:
        """`state.json`, rebuilt (and reported) when broken, or missing while other notes show
        the agent has worked here before."""
        read = await store.read(STATE_FILE)
        state, broken = await read_state(store)
        if broken or (
            read is None and [path for path in await store.list(SESSIONS_DIR) if path != note]
        ):
            self.state_rebuilt = True
        return reconcile(state, await _existing(store))

    # ------------------------------------------------------------ the Notes pass

    async def _notes_job(self, root: Path, path: PurePosixPath) -> None:
        store = self._folders(root)
        read = await store.read(path)
        meta = read_session_meta(path, read.text) if read is not None else None
        if read is None or meta is None or meta.notes == "done":
            return
        resolved = await self._llm.task_model("notes")
        budget = (str(root), str(path), resolved.task.provider_id, resolved.task.config.model)
        if self._attempts[budget] >= RUN_ATTEMPTS:
            return
        try:
            added = await self._notes_pass(store, path, read.text)
        except _UnusableError as error:
            self._attempts[budget] += 1
            logger.warning("Notes for %s in %s could not be taken: %s", path, root, error.message)
            await self._finish(self._note_failed(store, path, error.message))
            self.last_error = sentence(f"Notes for {path} could not be taken: {error.message}")
            # Nothing else is queued: during an outage the other notes would only hand the turn
            # back and forth until every retry is spent. They go again after the next pass that
            # works, or at the next start.
            return
        await self._queue_pending(root, skip=path)
        await self._requests(store)
        await self._automatic(store, added)

    async def _queue_pending(self, root: Path, *, skip: PurePosixPath) -> None:
        for meta in await session_metas(self._folders(root), self._cache):
            if meta.notes == "pending" and meta.path != skip:
                self.enqueue_notes(root, meta.path)

    async def _note_failed(self, store: FolderStore, path: PurePosixPath, message: str) -> None:
        def failed(text: str | None) -> str | None:
            meta = read_session_meta(path, text) if text is not None else None
            if text is None or meta is None or meta.notes == "done":
                return None
            return set_keys(text, {"notes_attempts": meta.attempts + 1, "notes_error": message})

        await self._guarded(store, path, failed)

    async def _notes_pass(self, store: FolderStore, path: PurePosixPath, text: str) -> list[str]:
        """Ask, then apply. Returns the titles of the goals this pass added."""
        state = await self._current_state(store, path)
        counts = key_counts(await session_metas(store, self._cache))
        progress, _ = await self._progress(store)
        to_check, matched = await filled(store, state)
        messages = notes_messages(
            transcript=transcript_for_model(text, TRANSCRIPT_BUDGET),
            profile=await self._learner.profile(),
            native_language=self._learner.native_language,
            known_keys=counts,
            progress=progress,
            to_check=to_check,
            today=self._today(),
        )
        answer = await self._ask("notes", messages, NotesAnswer)
        self.last_error = None  # the provider answers again; what goes wrong below says so
        # The answer is in: write all of it, even if the api is shutting down meanwhile.
        return await self._finish(self._apply_notes(store, path, answer, counts, matched, to_check))

    async def _apply_notes(
        self,
        store: FolderStore,
        path: PurePosixPath,
        answer: NotesAnswer,
        counts: Sequence[KeyCount],
        matched: Sequence[tuple[FilledItem, Verdict]],
        to_check: Sequence[FilledItem],
    ) -> list[str]:
        outcome = await self._complete_note(store, path, answer, {count.key for count in counts})
        if outcome == "conflict":
            msg = f"{path} kept changing while its notes were written"
            raise _UnusableError(msg)
        if outcome == "skipped":
            # The note was renamed, deleted or completed by the learner meanwhile: nothing of
            # this answer is applied (a renamed note gets its own pass under its new name).
            logger.info("%s was not completed: its notes are not applied", path)
            return []
        state, _ = await read_state(store)
        wrote, added = await self._update_progress(store, state, answer)
        judged = await write_verdicts_guarded(
            store, [*matched, *_model_verdicts(to_check, answer.verdicts)]
        )
        requests = [
            QueuedRequest(id=self._new_id(), text=request, source="conversation")
            for request in _requests_of(answer)
        ]

        def change(fresh: NotebookState) -> NotebookState:
            fresh = with_verdicts(fresh, judged)
            update: dict[str, object] = {"requests": [*fresh.requests, *requests]}
            if wrote is not None:
                update["agent_focus"] = wrote.focus
                update["agent_advice"] = list(wrote.advice) if wrote.advice is not None else None
            return fresh.model_copy(update=update)

        await self._change_state(store, change)
        return added

    async def _progress(self, store: FolderStore) -> tuple[ProgressData | None, str | None]:
        """`progress.md` and, when it cannot be read, why (the agent then leaves it alone)."""
        read = await store.read(PROGRESS_FILE)
        if read is None:
            return None, None
        try:
            return read_progress(read.text), None
        except BrokenProgressError as error:
            return None, str(error)

    async def _complete_note(
        self, store: FolderStore, path: PurePosixPath, answer: NotesAnswer, known: set[str]
    ) -> _Outcome:
        updates: dict[str, object] = {
            "notes": "done",
            "notes_error": None,
            "title": answer.title,
            "summary": answer.summary,
            "topic": slugify(answer.topic, fallback="conversation"),
            "mistakes": _mistakes(answer, known),
            "vocabulary": [word.model_dump() for word in answer.vocabulary],
            "requests": _requests_of(answer),
        }

        def complete(text: str | None) -> str | None:
            meta = read_session_meta(path, text) if text is not None else None
            if text is None or meta is None or meta.notes == "done":
                return None  # deleted, broken or completed by the learner: theirs to keep
            try:
                return set_keys(text, updates)
            except FrontMatterError:  # pragma: no cover (read_session_meta parsed it)
                return None

        return await self._guarded(store, path, complete)

    async def _update_progress(
        self, store: FolderStore, state: NotebookState, answer: NotesAnswer
    ) -> tuple[AgentWrote | None, list[str]]:
        """Apply the progress operations; what the agent now owns, and the goals it added."""
        wrote = AgentWrote(
            focus=state.agent_focus,
            advice=tuple(state.agent_advice) if state.agent_advice is not None else None,
        )
        result: list[tuple[AgentWrote, set[str]]] = []

        def apply(text: str | None) -> str | None:
            result.clear()
            try:
                titles = {goal.title.casefold() for goal in read_progress(text).goals}
                written, owned = apply_progress(
                    text, answer.progress, wrote=wrote, today=self._today(), now=self._now()
                )
            except BrokenProgressError as error:
                self.last_error = _progress_left_alone(str(error))
                logger.warning("progress.md was left alone: %s", error)
                return None
            result.append((owned, titles))
            return written

        if await self._guarded(store, PROGRESS_FILE, apply) != "written" or not result:
            return None, []
        owned, before = result[0]
        added: list[str] = []
        for raw in answer.progress.add_goals:
            title = raw.strip()[:GOAL_TITLE_MAX].strip()
            if title and title.casefold() not in before:
                before.add(title.casefold())
                added.append(title)
        return owned, added

    # ------------------------------------------------------------ checking answers

    async def _check_job(self, root: Path, path: PurePosixPath) -> None:
        """Judge the answers filled in one file: exact matches by the code, the rest by the
        Notes model. A failure (the provider, its answer, or the folder refusing the file) is
        kept for that file until its next check; exact matches are written whatever the model
        did."""
        self._check_errors.pop((root, path), None)
        store = self._folders(root)
        try:
            state, _ = await _write_step(read_state(store))
            to_check, matched = await _write_step(filled(store, state, path=path))
            verdicts = list(matched)
            failure: str | None = None
            if to_check:
                try:
                    verdicts += await self._judge(to_check)
                except _UnusableError as error:
                    failure = error.message
            if verdicts:
                await self._finish(_write_step(self._apply_verdicts(store, verdicts)))
        except _UnusableError as error:
            failure = error.message
        if failure is not None:
            logger.warning("Answers in %s could not be checked: %s", path, failure)
            self._check_errors[root, path] = failure
            self.last_error = sentence(f"Answers in {path} could not be checked: {failure}")

    async def _judge(self, to_check: Sequence[FilledItem]) -> list[tuple[FilledItem, Verdict]]:
        messages = check_messages(
            profile=await self._learner.profile(),
            native_language=self._learner.native_language,
            to_check=to_check,
        )
        answer = await self._ask("notes", messages, CheckAnswer)
        return _model_verdicts(to_check, answer.verdicts)

    async def _apply_verdicts(
        self, store: FolderStore, verdicts: Sequence[tuple[FilledItem, Verdict]]
    ) -> None:
        judged = await write_verdicts_guarded(store, verdicts)
        if judged:
            await self._change_state(store, partial(with_verdicts, judged=judged))

    # ------------------------------------------------------------ material

    async def _requests(self, store: FolderStore) -> None:
        """Make every queued request, in order; failures stay queued (then failed)."""
        state, _ = await read_state(store)
        for request in state.requests:
            try:
                made = await self._make_requested(store, request)
            except _UnusableError as error:
                logger.warning(
                    "Material request %s in %s failed: %s", request.id, store.root, error.message
                )
                self.last_error = sentence(f"A material request failed: {error.message}")
                await self._change_state(store, _request_failed(request.id, error.message))
                continue

            def done(
                fresh: NotebookState, request: QueuedRequest = request, made: _Made = made
            ) -> NotebookState:
                left = [queued for queued in fresh.requests if queued.id != request.id]
                return _record(fresh.model_copy(update={"requests": left}), made)

            await self._finish(self._change_state(store, done))

    async def _make_requested(self, store: FolderStore, request: QueuedRequest) -> _Made:
        state, _ = await read_state(store)
        counts = key_counts(await session_metas(store, self._cache))
        avoid = [created.path for created in state.deleted]
        plan = await self._ask(
            "material",
            plan_messages(
                request=request.text,
                profile=await self._learner.profile(),
                native_language=self._learner.native_language,
                known_keys=counts,
                avoid=avoid,
            ),
            MaterialPlan,
        )
        if plan.kind == "exercises":
            key = normalise_key(
                slugify(plan.key or "", fallback=plan.title), {count.key for count in counts}
            )
            known = next((count for count in counts if count.key == key), None)
            return await self._exercises(
                store,
                key=key,
                label=known.label if known else plan.title,
                examples=known.examples if known else (),
                request=request.text,
                must_exist=False,
            )
        return await self._guide(store, plan, request=request.text, key=None)

    async def _exercises(
        self,
        store: FolderStore,
        *,
        key: str,
        label: str,
        examples: Sequence[str],
        request: str | None,
        must_exist: bool,
    ) -> _Made:
        """A new set at the end of the key's file. `must_exist`: the file is being continued,
        so if the learner deleted it meanwhile nothing is written."""
        exercises = await self._ask(
            "material",
            exercises_messages(
                key=key,
                label=label,
                examples=examples,
                profile=await self._learner.profile(),
                native_language=self._learner.native_language,
                request=request,
            ),
            ExerciseSet,
        )
        path = exercises_path(key)
        written: list[tuple[bool, list[ExerciseItemRecord]]] = []

        def add(text: str | None) -> str | None:
            written.clear()
            if text is None and must_exist:
                return None
            number = max((int(found) for found in _SET_HEADING.findall(text or "")), default=0)
            new_text, records = append_set(
                text, key=key, exercises=exercises, set_number=number + 1, today=self._today()
            )
            written.append((text is None, records))
            return new_text

        outcome = await _write_step(self._guarded(store, path, add))
        if outcome != "written" or not written:
            msg = f"{path} was deleted or kept changing while the exercises were written"
            raise _UnusableError(msg)
        is_new, records = written[0]
        created = (
            CreatedFile(path=str(path), kind="exercises", key=key, created=self._today())
            if is_new
            else None
        )
        return _Made(created=created, items=records)

    async def _guide(
        self, store: FolderStore, plan: MaterialPlan, *, request: str | None, key: str | None
    ) -> _Made:
        body = await self._stream(
            "material",
            guide_messages(
                plan=plan,
                profile=await self._learner.profile(),
                native_language=self._learner.native_language,
                request=request,
            ),
        )
        category = plan.category or "general"
        text = render_guide(
            title=plan.title, category=category, body=body, request=request, created=self._today()
        )
        path = await _write_step(_free_write(store, guide_path(category, plan.title), text))
        created = CreatedFile(
            path=str(path), kind="guide", key=key or slugify(plan.title), created=self._today()
        )
        return _Made(created=created, items=[])

    async def _automatic(self, store: FolderStore, added: Sequence[str]) -> None:
        """With Automatic material on: exercises for recurring mistakes, then a guide per goal
        added in this pass; at most `AUTO_ITEMS_PER_CONVERSATION` tries, never what was
        deleted."""
        if not await self._auto_material():
            return
        existing = await _existing(store)
        state, _ = await read_state(store)
        state = reconcile(state, existing)
        counts = key_counts(await session_metas(store, self._cache))
        makers: list[Callable[[], Coroutine[Any, Any, _Made]]] = [
            _bind(self._auto_exercises, store, count, str(exercises_path(count.key)) in existing)
            for count in _exercise_candidates(state, counts, existing)
        ]
        makers += [
            _bind(self._goal_guide, store, title)
            for title in added
            if not was_deleted(state, "guide", slugify(title))
        ]
        for make in makers[:AUTO_ITEMS_PER_CONVERSATION]:
            try:
                made = await make()
            except _UnusableError as error:
                logger.warning("Automatic material in %s failed: %s", store.root, error.message)
                # A file the learner deleted meanwhile is remembered as deleted now.
                await self._finish(self._change_state(store, lambda fresh: fresh))
                continue
            await self._finish(self._change_state(store, partial(_record, made=made)))

    async def _auto_exercises(self, store: FolderStore, count: KeyCount, exists: bool) -> _Made:
        return await self._exercises(
            store,
            key=count.key,
            label=count.label,
            examples=count.examples,
            request=None,
            must_exist=exists,
        )

    async def _goal_guide(self, store: FolderStore, title: str) -> _Made:
        state, _ = await read_state(store)
        plan = await self._ask(
            "material",
            plan_messages(
                request=f"A guide for the learner's new goal: {title}",
                profile=await self._learner.profile(),
                native_language=self._learner.native_language,
                known_keys=[],
                avoid=[created.path for created in state.deleted],
            ),
            MaterialPlan,
        )
        guide = plan.model_copy(update={"kind": "guide"})
        return await self._guide(store, guide, request=None, key=slugify(title))

    async def _finish[T](self, step: Coroutine[Any, Any, T]) -> T:
        """Run `step` to the end even if the job is cancelled meanwhile (the api shutting
        down): once a model has answered, its results are written whole. The job itself stops
        at once; the writes, short file operations, finish on their own."""
        task = asyncio.ensure_future(step)
        self._finishing.add(task)
        task.add_done_callback(self._finishing.discard)
        return await asyncio.shield(task)

    def _today(self) -> date:
        return self._now().date()


# ---------------------------------------------------------------- helpers


async def _write_step[T](step: Awaitable[T]) -> T:
    """A folder that refuses a write (a link out of it, a read-only folder, a missing drive)
    fails the step like any other failure, so it is counted and reported."""
    try:
        return await step
    except (PathOutsideFolderError, FolderUnavailableError) as error:
        raise _UnusableError(" ".join(str(error).split())[:_ERROR_MAX]) from None


def _bind[*A](
    make: Callable[[*A], Coroutine[Any, Any, _Made]], *args: *A
) -> Callable[[], Coroutine[Any, Any, _Made]]:
    return lambda: make(*args)


def _progress_left_alone(reason: str) -> str:
    return f"progress.md could not be read ({reason.rstrip('. ')}); the agent left it alone."


def _safe(message: str, resolved: TaskModel) -> str:
    """A message to store or show: without the provider's key, at most `_ERROR_MAX` chars."""
    key = resolved.task.config.api_key.get_secret_value()
    if len(key) >= _MIN_REDACTED:
        message = message.replace(key, "[API key]")
    message = " ".join(message.split())
    return message if len(message) <= _ERROR_MAX else message[: _ERROR_MAX - 1] + "…"


def _requests_of(answer: NotesAnswer) -> list[str]:
    """What the learner asked for, trimmed and bounded like a request from Settings."""
    texts = (" ".join(request.split())[:REQUEST_MAX_CHARS].strip() for request in answer.requests)
    return [text for text in texts if text]


def _mistakes(answer: NotesAnswer, known: set[str]) -> list[dict[str, object]]:
    """One entry per key: the same mistake listed twice (or spelled two ways) is one."""
    labels: dict[str, str] = {}
    examples: dict[str, list[str]] = {}
    for mistake in answer.mistakes:
        key = normalise_key(mistake.key, known)
        labels.setdefault(key, mistake.label)
        kept = examples.setdefault(key, [])
        kept.extend(example for example in dict.fromkeys(mistake.examples) if example not in kept)
    return [
        {"key": key, "label": label, "examples": examples[key][:_EXAMPLES_MAX]}
        for key, label in labels.items()
    ]


def _model_verdicts(
    to_check: Sequence[FilledItem], verdicts: Sequence[VerdictAnswer]
) -> list[tuple[FilledItem, Verdict]]:
    by_id = {verdict.item: verdict for verdict in verdicts}
    return [
        (
            item,
            Verdict(
                item.record.id, by_id[item.record.id].correct, by_id[item.record.id].explanation
            ),
        )
        for item in to_check
        if item.record.id in by_id
    ]


def _request_failed(request_id: str, message: str) -> Callable[[NotebookState], NotebookState]:
    def failed(fresh: NotebookState) -> NotebookState:
        requests: list[QueuedRequest] = []
        failures = list(fresh.failed)
        for queued in fresh.requests:
            if queued.id != request_id:
                requests.append(queued)
                continue
            attempts = queued.attempts + 1
            if attempts >= MAX_REQUEST_ATTEMPTS:
                failures.append(FailedRequest(id=queued.id, text=queued.text, error=message))
            else:
                requests.append(queued.model_copy(update={"attempts": attempts, "error": message}))
        return fresh.model_copy(update={"requests": requests, "failed": failures})

    return failed


def _record(state: NotebookState, made: _Made) -> NotebookState:
    created = [*state.created, made.created] if made.created is not None else state.created
    return state.model_copy(update={"created": created, "items": [*state.items, *made.items]})


def _exercise_candidates(
    state: NotebookState, counts: Sequence[KeyCount], existing: set[str]
) -> list[KeyCount]:
    """Recurring keys that need a set: no file yet (and not deleted), or every recorded item in
    theirs answered."""
    candidates: list[KeyCount] = []
    for count in recurring(counts):
        path = str(exercises_path(count.key))
        if was_deleted(state, "exercises", slugify(count.key)):
            continue
        records = [item for item in state.items if item.path == path]
        if path not in existing or (records and all(item.verdict for item in records)):
            candidates.append(count)
    return candidates


async def _existing(store: FolderStore) -> set[str]:
    return {str(path) for path in await store.list(PurePosixPath("."), recursive=True)}


async def _free_write(store: FolderStore, base: PurePosixPath, text: str) -> PurePosixPath:
    """Write `text` at `base`, or `-2`, `-3`… when that name is taken; never overwrite."""
    for number in range(1, 100):
        path = base if number == 1 else base.with_name(f"{base.stem}-{number}{base.suffix}")
        if await store.write_if_unchanged(path, text, None):
            return path
    msg = f"No free name for {base}"
    raise _UnusableError(msg)
