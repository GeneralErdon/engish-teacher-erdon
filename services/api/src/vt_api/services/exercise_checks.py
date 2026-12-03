"""Checking the exercises the learner filled in, shared by the note-taker's Notes pass, its check
jobs and the library's "Check answers": which recorded items hold an answer, which are exact
matches the code can grade, and writing verdicts only under the answer that was judged.

A verdict is never written twice: an item already followed by a verdict line counts as judged,
whoever wrote it, so two checks near each other cannot both write one.
"""

import logging
from collections.abc import Callable, Mapping, Sequence
from pathlib import PurePosixPath
from typing import Literal

from vt_api.domain.notebook.exercises import FilledItem, Verdict, answer_matches, filled_items
from vt_api.domain.notebook.exercises import write_verdicts as _write_verdicts
from vt_api.domain.notebook.state import NotebookState
from vt_api.ports.notebook import FolderStore

logger = logging.getLogger(__name__)

type Judged = dict[str, Literal["right", "wrong"]]


async def filled(
    store: FolderStore, state: NotebookState, *, path: PurePosixPath | None = None
) -> tuple[list[FilledItem], list[tuple[FilledItem, Verdict]]]:
    """Recorded, unjudged items the learner filled in: those a model must judge, and those the
    code matched exactly. With `path`, only that file is read."""
    to_judge: list[FilledItem] = []
    matched: list[tuple[FilledItem, Verdict]] = []
    waiting = [item for item in state.items if item.verdict is None]
    paths = [str(path)] if path is not None else list(dict.fromkeys(i.path for i in waiting))
    for file in paths:
        records = [item for item in state.items if item.path == file]
        if not any(item.verdict is None for item in records):
            continue
        read = await store.read(PurePosixPath(file))
        if read is None:
            continue
        for item in filled_items(read.text, records):
            if answer_matches(item.answer, item.record.answers):
                matched.append((item, Verdict(item.record.id, correct=True, explanation="")))
            else:
                to_judge.append(item)
    return to_judge, matched


async def _guarded(
    store: FolderStore, path: PurePosixPath, apply: Callable[[str | None], str | None]
) -> bool:
    """Read, change, write only if nobody wrote in between (once more if someone did); `apply`
    returning `None` leaves the file alone."""
    for _ in range(2):
        read = await store.read(path)
        text = apply(read.text if read else None)
        if text is None:
            return False
        if await store.write_if_unchanged(path, text, read.stamp if read else None):
            return True
    logger.warning("%s kept changing while its verdicts were written; left alone", path)
    return False


async def write_verdicts_guarded(
    store: FolderStore, verdicts: Sequence[tuple[FilledItem, Verdict]]
) -> Judged:
    """Write each verdict under its item, only while the item still holds the answer that was
    judged and has no verdict line yet; the verdicts actually written, by item id."""
    judged: Judged = {}
    for path in dict.fromkeys(item.record.path for item, _ in verdicts):
        mine = [(item, verdict) for item, verdict in verdicts if item.record.path == path]
        kept: list[tuple[FilledItem, Verdict]] = []

        def mark(
            text: str | None,
            mine: Sequence[tuple[FilledItem, Verdict]] = mine,
            kept: list[tuple[FilledItem, Verdict]] = kept,
        ) -> str | None:
            kept.clear()
            if text is None:
                return None
            records = [item.record for item, _ in mine]
            now = {item.record.id: item.answer for item in filled_items(text, records)}
            kept.extend(pair for pair in mine if now.get(pair[0].record.id) == pair[0].answer)
            return _write_verdicts(text, kept) if kept else None

        if await _guarded(store, PurePosixPath(path), mark):
            for item, verdict in kept:
                judged[item.record.id] = "right" if verdict.correct else "wrong"
    return judged


def with_verdicts(
    state: NotebookState, judged: Mapping[str, Literal["right", "wrong"]]
) -> NotebookState:
    """`state` with the verdicts written, on the items still waiting for one."""
    if not judged:
        return state
    items = [
        item.model_copy(update={"verdict": judged[item.id]})
        if item.id in judged and item.verdict is None
        else item
        for item in state.items
    ]
    return state.model_copy(update={"items": items})
