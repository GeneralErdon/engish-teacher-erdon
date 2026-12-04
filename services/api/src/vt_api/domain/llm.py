"""Chat model providers: the catalogue of presets, the registry of providers the user set up,
and which provider and model each AI task uses.

Pure: no I/O. Adapters speak the wire protocols (`vt_api.adapters`), the repository stores the
settings, and `vt_api.services.llm` ties them together.
"""

from collections.abc import Mapping
from dataclasses import dataclass, replace
from typing import Literal

from pydantic import SecretStr

from vt_contracts.llm import (
    ENVIRONMENT_PROVIDER_ID,
    LLM_TASKS,
    LlmSettingsView,
    LlmTask,
    ProviderConnection,
    ProviderCreate,
    ProviderInfo,
    ProviderKind,
    ProviderUpdate,
    RegisteredProviderView,
    TaskInput,
    TaskView,
    WireProtocol,
)

PROVIDERS: Mapping[ProviderKind, ProviderInfo] = {
    info.kind: info
    for info in (
        ProviderInfo(
            kind="ollama",
            label="Ollama",
            description="Open models running on this computer with Ollama. Free and private.",
            protocol="ollama",
            default_base_url="http://localhost:11434",
            base_url_hint="From the Docker api, use http://host.docker.internal:11434",
            api_key="optional",
            api_key_url=None,
            suggested_model="",
        ),
        ProviderInfo(
            kind="ollama_cloud",
            label="Ollama Cloud",
            description="Large open models hosted by Ollama. Free tier with usage limits.",
            protocol="ollama",
            default_base_url="https://ollama.com",
            base_url_hint="https://ollama.com",
            api_key="required",
            api_key_url="https://ollama.com/settings/keys",
            suggested_model="",
        ),
        ProviderInfo(
            kind="openai",
            label="OpenAI",
            description="GPT models through the OpenAI API. Paid per token.",
            protocol="openai",
            default_base_url="https://api.openai.com/v1",
            base_url_hint="Ends in /v1",
            api_key="required",
            api_key_url="https://platform.openai.com/api-keys",
            suggested_model="",
        ),
        ProviderInfo(
            kind="anthropic",
            label="Anthropic",
            description="Claude models through the Anthropic API. Paid per token.",
            protocol="anthropic",
            default_base_url="https://api.anthropic.com",
            base_url_hint="Without /v1",
            api_key="required",
            api_key_url="https://platform.claude.com/settings/keys",
            suggested_model="claude-opus-5-5",
        ),
        ProviderInfo(
            kind="gemini",
            label="Google Gemini",
            description="Gemini models through Google AI Studio. Free tier with usage limits.",
            protocol="openai",
            default_base_url="https://generativelanguage.googleapis.com/v1beta/openai",
            base_url_hint="Gemini's OpenAI-compatible endpoint",
            api_key="required",
            api_key_url="https://aistudio.google.com/apikey",
            suggested_model="gemini-3.8-flash",
        ),
        ProviderInfo(
            kind="openai_compatible",
            label="OpenAI-compatible",
            description=(
                "Any server that speaks the OpenAI Chat Completions API: llama.cpp, LM Studio, "
                "vLLM, OpenRouter, Groq..."
            ),
            protocol="openai",
            default_base_url="",
            base_url_hint="Usually ends in /v1, e.g. http://localhost:1234/v1 for LM Studio",
            api_key="optional",
            api_key_url=None,
            suggested_model="",
        ),
        ProviderInfo(
            kind="anthropic_compatible",
            label="Anthropic-compatible",
            description="Any server that speaks the Anthropic Messages API.",
            protocol="anthropic",
            default_base_url="",
            base_url_hint="The base URL the provider gives for Anthropic clients, without /v1",
            api_key="optional",
            api_key_url=None,
            suggested_model="",
        ),
    )
}
"""Every preset, in the order the settings screen lists them."""

_KEY_HINT_MIN_LENGTH = 12
"""Shorter keys get no hint: four characters of a short key reveal too much of it."""


class InvalidSettingsError(ValueError):
    """Settings the user tried to save are incomplete (e.g. a required key is missing)."""


type ProviderErrorReason = Literal[
    "auth", "not_found", "rate_limited", "bad_request", "unavailable", "connection"
]


class ProviderError(Exception):
    """A provider call failed. `message` is safe to show to the user (it never holds a key)."""

    def __init__(self, reason: ProviderErrorReason, message: str) -> None:
        super().__init__(message)
        self.reason: ProviderErrorReason = reason
        self.message = message


@dataclass(frozen=True, slots=True)
class ChatMessage:
    role: Literal["system", "user", "assistant"]
    content: str


@dataclass(frozen=True, slots=True)
class ProviderConfig:
    """How to reach one provider. `model` may be empty when only listing models."""

    kind: ProviderKind
    base_url: str
    model: str
    api_key: SecretStr

    @property
    def protocol(self) -> WireProtocol:
        return PROVIDERS[self.kind].protocol


READ_ONLY_MESSAGE = (
    "The environment's provider comes from the VT_LLM_* variables and cannot be changed here."
)

_TASK_LABELS: Mapping[LlmTask, str] = {
    "conversation": "Conversation",
    "corrections": "Corrections",
    "notes": "Notes",
    "material": "Material",
}


class UnknownProviderError(LookupError):
    """No registered provider has this id."""

    def __init__(self, provider_id: str) -> None:
        self.message = f"No provider with id {provider_id}."
        super().__init__(self.message)

    def __str__(self) -> str:
        return self.message


class ProviderInUseError(InvalidSettingsError):
    """A provider cannot be deleted while tasks use it. `tasks` are in `LLM_TASKS` order."""

    def __init__(self, name: str, tasks: tuple[LlmTask, ...]) -> None:
        labels = [_TASK_LABELS[task] for task in tasks]
        listed = labels[0] if len(labels) == 1 else f"{', '.join(labels[:-1])} and {labels[-1]}"
        them = "it" if len(labels) == 1 else "them"
        super().__init__(f"{name} is used by {listed}: choose another provider for {them} first.")
        self.tasks = tasks


@dataclass(frozen=True, slots=True)
class RegisteredProvider:
    """A provider the user registered (or the environment's): its key is entered once."""

    id: str
    name: str
    kind: ProviderKind
    base_url: str
    api_key: SecretStr
    from_environment: bool = False

    def config(self, model: str) -> ProviderConfig:
        return ProviderConfig(self.kind, self.base_url, model, self.api_key)


@dataclass(frozen=True, slots=True)
class TaskAssignment:
    provider_id: str
    model: str


@dataclass(frozen=True, slots=True)
class SavedLlmSettings:
    """What the repository stores. Never holds the environment's provider (its key stays in the
    environment); tasks may point at it."""

    providers: tuple[RegisteredProvider, ...]
    """In creation order."""
    tasks: Mapping[LlmTask, TaskAssignment]
    """A missing task follows the conversation ("Same as conversation")."""


@dataclass(frozen=True, slots=True)
class LlmConfig:
    """Every registered provider, the environment's first, and the task assignments."""

    providers: Mapping[str, RegisteredProvider]
    tasks: Mapping[LlmTask, TaskAssignment]
    """Always has the conversation; a missing task follows it."""
    source: Literal["environment", "saved"]

    def __post_init__(self) -> None:
        if "conversation" not in self.tasks:
            msg = "the conversation task needs a provider and a model"
            raise ValueError(msg)
        for task, assignment in self.tasks.items():
            if assignment.provider_id not in self.providers:
                msg = f"the {task} task uses an unknown provider {assignment.provider_id!r}"
                raise ValueError(msg)

    def saved(self) -> SavedLlmSettings:
        return SavedLlmSettings(
            providers=tuple(p for p in self.providers.values() if not p.from_environment),
            tasks=dict(self.tasks),
        )


@dataclass(frozen=True, slots=True)
class ResolvedTask:
    """The provider and model a task uses, after following "Same as conversation"."""

    provider_id: str
    provider_name: str
    config: ProviderConfig


def environment_config(
    *,
    kind: ProviderKind,
    base_url: str,
    model: str,
    api_key: SecretStr,
    name: str | None = None,
) -> LlmConfig:
    """The `VT_LLM_*` variables as a config: a read-only provider the conversation uses until
    the user saves something from the UI. Local mode names it "This computer": the local
    router."""
    provider = RegisteredProvider(
        id=ENVIRONMENT_PROVIDER_ID,
        name=name if name is not None else f"{PROVIDERS[kind].label} (environment)",
        kind=kind,
        base_url=base_url.rstrip("/"),
        api_key=api_key,
        from_environment=True,
    )
    return LlmConfig(
        providers={provider.id: provider},
        tasks={"conversation": TaskAssignment(provider.id, model)},
        source="environment",
    )


def merge_saved(environment: LlmConfig, saved: SavedLlmSettings) -> tuple[LlmConfig, list[LlmTask]]:
    """The saved settings on top of the environment's provider, and the tasks dropped because
    their provider is gone (a dropped conversation goes back to the environment's)."""
    providers = {
        **environment.providers,
        **{p.id: p for p in saved.providers if p.id not in environment.providers},
    }
    tasks: dict[LlmTask, TaskAssignment] = {}
    dropped: list[LlmTask] = []
    for task in LLM_TASKS:
        assignment = saved.tasks.get(task)
        if assignment is None:
            continue
        if assignment.provider_id in providers:
            tasks[task] = assignment
        else:
            dropped.append(task)
    tasks.setdefault("conversation", environment.tasks["conversation"])
    in_order = {task: tasks[task] for task in LLM_TASKS if task in tasks}
    return LlmConfig(providers=providers, tasks=in_order, source="saved"), dropped


def _saved(
    config: LlmConfig,
    *,
    providers: Mapping[str, RegisteredProvider] | None = None,
    tasks: Mapping[LlmTask, TaskAssignment] | None = None,
) -> LlmConfig:
    if tasks is not None:
        # Always in display order, so a config compares and saves the same however it was built.
        tasks = {task: tasks[task] for task in LLM_TASKS if task in tasks}
    return LlmConfig(
        providers=config.providers if providers is None else providers,
        tasks=config.tasks if tasks is None else tasks,
        source="saved",
    )


def _registered(config: LlmConfig, provider_id: str) -> RegisteredProvider:
    try:
        return config.providers[provider_id]
    except KeyError:
        raise UnknownProviderError(provider_id) from None


def _editable(config: LlmConfig, provider_id: str) -> RegisteredProvider:
    provider = _registered(config, provider_id)
    if provider.from_environment:
        raise InvalidSettingsError(READ_ONLY_MESSAGE)
    return provider


def _check_name(config: LlmConfig, name: str, *, except_id: str | None = None) -> None:
    taken = {p.name.casefold() for p in config.providers.values() if p.id != except_id}
    if name.casefold() in taken:
        msg = f"A provider named {name} already exists."
        raise InvalidSettingsError(msg)


def _check_key(kind: ProviderKind, api_key: SecretStr) -> None:
    if PROVIDERS[kind].api_key == "required" and not api_key.get_secret_value():
        msg = f"{PROVIDERS[kind].label} needs an API key."
        raise InvalidSettingsError(msg)


def add_provider(config: LlmConfig, create: ProviderCreate, new_id: str) -> LlmConfig:
    """`config` with a new provider. Raises `InvalidSettingsError`."""
    if new_id in config.providers:
        msg = f"provider id {new_id!r} is already taken"
        raise ValueError(msg)
    _check_name(config, create.name)
    api_key = SecretStr(create.api_key or "")
    _check_key(create.kind, api_key)
    provider = RegisteredProvider(new_id, create.name, create.kind, create.base_url, api_key)
    return _saved(config, providers={**config.providers, new_id: provider})


def update_provider(config: LlmConfig, provider_id: str, update: ProviderUpdate) -> LlmConfig:
    """`config` with one provider changed, in place. A new URL without a new key drops the
    saved key: a key is never sent to a server it was not entered for."""
    current = _editable(config, provider_id)
    _check_name(config, update.name, except_id=provider_id)
    if update.api_key is not None:
        api_key = SecretStr(update.api_key)
    elif update.base_url == current.base_url:
        api_key = current.api_key
    else:
        api_key = SecretStr("")
    _check_key(current.kind, api_key)
    updated = replace(current, name=update.name, base_url=update.base_url, api_key=api_key)
    providers = {pid: updated if pid == provider_id else p for pid, p in config.providers.items()}
    return _saved(config, providers=providers)


def remove_provider(config: LlmConfig, provider_id: str) -> LlmConfig:
    """`config` without a provider. Raises `ProviderInUseError` while a task uses it."""
    provider = _editable(config, provider_id)
    users = tuple(
        task
        for task in LLM_TASKS
        if (assignment := config.tasks.get(task)) is not None
        and assignment.provider_id == provider_id
    )
    if users:
        raise ProviderInUseError(provider.name, users)
    return _saved(
        config, providers={pid: p for pid, p in config.providers.items() if pid != provider_id}
    )


def assign_task(config: LlmConfig, task: LlmTask, update: TaskInput) -> LlmConfig:
    """`config` with a task on a provider and model, or following the conversation."""
    if update.same_as_conversation:
        if task == "conversation":
            msg = "Conversation needs its own provider and model."
            raise InvalidSettingsError(msg)
        return _saved(config, tasks={t: a for t, a in config.tasks.items() if t != task})
    if update.provider_id is None or update.model is None:  # `TaskInput` rules this out
        msg = "Choose a provider and a model."
        raise InvalidSettingsError(msg)
    _registered(config, update.provider_id)
    assignment = TaskAssignment(update.provider_id, update.model)
    return _saved(config, tasks={**config.tasks, task: assignment})


def resolve_task(config: LlmConfig, task: LlmTask) -> ResolvedTask:
    """The provider and model `task` uses, following the conversation where it does."""
    assignment = config.tasks.get(task) or config.tasks["conversation"]
    provider = config.providers[assignment.provider_id]
    return ResolvedTask(provider.id, provider.name, provider.config(assignment.model))


def provider_config(config: LlmConfig, provider_id: str, model: str = "") -> ProviderConfig:
    """A registered provider with its saved key. Raises `UnknownProviderError`."""
    return _registered(config, provider_id).config(model)


def listing_connection(config: LlmConfig, connection: ProviderConnection) -> ProviderConfig:
    """What to call to list models from a connection that may not be saved yet.

    With no key given, the saved key of `connection.provider_id` is reused, but only for that
    provider's own preset and URL.
    """
    if connection.api_key is not None:
        api_key = SecretStr(connection.api_key)
    else:
        saved = config.providers.get(connection.provider_id or "")
        same_server = (
            saved is not None
            and saved.kind == connection.kind
            and saved.base_url == connection.base_url
        )
        api_key = saved.api_key if saved is not None and same_server else SecretStr("")
    return ProviderConfig(connection.kind, connection.base_url, "", api_key)


def _key_hint(api_key: SecretStr) -> str | None:
    secret = api_key.get_secret_value()
    return f"…{secret[-4:]}" if len(secret) >= _KEY_HINT_MIN_LENGTH else None


def _task_view(task: LlmTask, assignment: TaskAssignment | None) -> TaskView:
    if assignment is None:
        return TaskView(task=task, provider_id=None, model=None, same_as_conversation=True)
    return TaskView(
        task=task,
        provider_id=assignment.provider_id,
        model=assignment.model,
        same_as_conversation=False,
    )


def to_view(config: LlmConfig) -> LlmSettingsView:
    """The settings as the UI sees them: no keys; providers in registry order, every task."""
    providers = [
        RegisteredProviderView(
            id=p.id,
            name=p.name,
            kind=p.kind,
            base_url=p.base_url,
            api_key_set=bool(p.api_key.get_secret_value()),
            api_key_hint=_key_hint(p.api_key),
            from_environment=p.from_environment,
        )
        for p in config.providers.values()
    ]
    tasks = [_task_view(task, config.tasks.get(task)) for task in LLM_TASKS]
    return LlmSettingsView(source=config.source, providers=providers, tasks=tasks)
