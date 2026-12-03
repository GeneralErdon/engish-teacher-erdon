"""The note-taker's records after the learner renames something it made."""

from pathlib import PurePosixPath

from vt_api.domain.notebook.state import NotebookState


def _moved_path(path: str, source: PurePosixPath, target: PurePosixPath) -> str | None:
    """`path` after `source` became `target`, or `None` when the move does not touch it."""
    current = PurePosixPath(path)
    if current == source:
        return str(target)
    if source in current.parents:
        return str(target / current.relative_to(source))
    return None


def moved(state: NotebookState, source: PurePosixPath, target: PurePosixPath) -> NotebookState:
    """`state` with the files it created, and their exercise items, at their new paths: the file
    `source` itself, or everything under the folder `source`. The rest is untouched."""
    created = [
        record.model_copy(update={"path": new})
        if (new := _moved_path(record.path, source, target))
        else record
        for record in state.created
    ]
    items = [
        item.model_copy(update={"path": new})
        if (new := _moved_path(item.path, source, target))
        else item
        for item in state.items
    ]
    if created == state.created and items == state.items:
        return state
    return state.model_copy(update={"created": created, "items": items})
