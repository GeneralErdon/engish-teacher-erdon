"""The learning folder: the `/v1/notebook` REST API between the UI and `api`.

Every conversation is saved as a Markdown note in the learning folder, and a note-taking agent
completes it, keeps the learner's goals and writes exercises and guides. The folder is wherever
the api runs: `VT_NOTES_DIR`, unless another one is saved from Settings.
"""

from typing import Annotated, Literal

from pydantic import BaseModel, BeforeValidator, ConfigDict, StringConstraints


def _blank_is_none(value: object) -> object:
    if isinstance(value, str):
        value = value.strip()
        return value or None
    return value


class NotebookSettings(BaseModel):
    """What the learner can change from Settings. Body of `PUT /v1/notebook`."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    folder: Annotated[
        Annotated[str, StringConstraints(max_length=1024)] | None, BeforeValidator(_blank_is_none)
    ] = None
    """An absolute path on the machine that runs the api; `None` (or blank): `VT_NOTES_DIR`."""
    auto_material: bool = False
    """Also create material unasked: exercises for a recurring mistake, a guide per new goal."""


class FailedRequestView(BaseModel):
    """A material request that failed too often to be retried; the learner may dismiss it."""

    model_config = ConfigDict(frozen=True)

    id: str
    text: str
    error: str


class NotebookView(BaseModel):
    """Body of `GET`/`PUT /v1/notebook` and of the `202` that queues a request."""

    model_config = ConfigDict(frozen=True)

    folder: str
    """The folder in use, absolute."""
    folder_source: Literal["saved", "environment"]
    auto_material: bool
    pending_notes: int
    """Saved conversations the note-taker has not completed yet."""
    pending_requests: int
    failed_requests: list[FailedRequestView]
    last_error: str | None
    """The latest problem the note-taker or the folder reported, if any."""
    state_rebuilt: bool
    """The agent's records (`.tutor/state.json`) were missing or broken and were rebuilt."""


class MaterialRequest(BaseModel):
    """Body of `POST /v1/notebook/requests`: exercises or a guide, in the learner's words."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    text: Annotated[str, StringConstraints(strip_whitespace=True, min_length=1, max_length=500)]
