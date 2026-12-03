"""Local mode (the all-in-one desktop app): the engines the api runs, and the first-run setup."""

from typing import Literal

from pydantic import BaseModel, ConfigDict

type LocalTier = Literal["small", "medium", "large"]
"""The sizes of the local chat models (`domain/local_models.py`)."""


class EngineStatus(BaseModel):
    """One engine the api runs: `llama-server` (the router: the voice and the local chat
    models) or `whisper-server` (speech recognition)."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    engine: Literal["recognition", "router"]
    state: Literal["stopped", "starting", "running", "failed"]
    message: str | None = None
    """When failed: what happened, the engine's binary and its log file."""
