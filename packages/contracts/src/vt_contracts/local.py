"""Local mode (the all-in-one desktop app): the engines the api runs, and the first-run setup."""

from typing import Literal

from pydantic import BaseModel, ConfigDict

from vt_contracts.llm import LlmTask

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


class GpuInfo(BaseModel):
    """A GPU the engines can use, as `llama-server --list-devices` reports it."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    name: str
    total_mb: int
    free_mb: int
    integrated: bool
    """It shares the system's memory (Intel Lunar Lake, AMD 780M): ggml's `uma` flag."""


class ChatRecommendation(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    choice: Literal["local", "api"]
    tier: LocalTier
    """The local tier on offer: the one that fits, or `small` when the advice is an API."""


class SystemReport(BaseModel):
    """`GET /v1/system`: this computer, for the first-run screen."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    gpus: list[GpuInfo]
    ram_total_mb: int
    ram_available_mb: int
    disk_free_mb: int
    """On the models folder."""
    recommendation: ChatRecommendation
    engines: list[EngineStatus]


class SetupItem(BaseModel):
    """One model the first run downloads."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    key: str
    label: str
    approx_mb: int
    state: Literal["needed", "waiting", "downloading", "done", "failed"]
    done_bytes: int = 0
    total_bytes: int | None = None
    error: str | None = None


class SetupState(BaseModel):
    """`GET /v1/setup`: derived from the models folder and the settings, never stored."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    voice_ready: bool
    """The selected speech recognition model and Kokoro are installed."""
    chat_ready: bool
    """The conversation has a usable provider: "This computer" with its model installed, or a
    saved provider."""
    ready: bool
    running: bool
    """The download queue runs."""
    items: list[SetupItem]


class SetupChoice(BaseModel):
    """`POST /v1/setup`: the chat model chosen on the first-run screen."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    chat: Literal["local", "api"]
    tier: LocalTier | None = None
    """Required with `local`."""


class LocalChatModel(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    key: str
    tier: LocalTier
    label: str
    alias: str
    approx_mb: int
    state: Literal["installed", "downloading", "available"]
    done_bytes: int | None = None
    total_bytes: int | None = None
    in_use_by: list[LlmTask] = []


class LocalChatModels(BaseModel):
    """`GET /v1/llm/local-models`."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    models: list[LocalChatModel]
    last_error: str | None = None
