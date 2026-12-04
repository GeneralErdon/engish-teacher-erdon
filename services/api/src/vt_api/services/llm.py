"""Use cases behind the `/v1/llm/*` API: the registry of providers, which provider and model each
task uses, model lists and connection tests; and the chat models a conversation runs on."""

import asyncio
import logging
import time
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from uuid import uuid4

from vt_api.domain.llm import (
    PROVIDERS,
    ChatMessage,
    LlmConfig,
    ProviderError,
    ResolvedTask,
    SavedLlmSettings,
    TaskAssignment,
    add_provider,
    assign_task,
    listing_connection,
    merge_saved,
    provider_config,
    remove_provider,
    resolve_task,
    to_view,
    update_provider,
)
from vt_api.ports.llm import ChatModel, ChatModelFactory, LlmConfigRepository
from vt_contracts.llm import (
    ENVIRONMENT_PROVIDER_ID,
    ConnectionTestResult,
    LlmSettingsView,
    LlmTask,
    ProviderConnection,
    ProviderCreate,
    ProviderInfo,
    ProviderUpdate,
    TaskInput,
    TaskTestRequest,
)

logger = logging.getLogger(__name__)

TEST_PROMPT = (ChatMessage("user", "Say hello to an English learner in one short sentence."),)
TEST_TIMEOUT_S = 60.0
"""Reasoning models can think for a while before the first word; past this, report a failure."""
MAX_REPLY_CHARS = 300


def _new_id() -> str:
    return uuid4().hex


@dataclass(frozen=True, slots=True)
class SessionModels:
    """The chat models a conversation runs on, one per task, resolved when it starts."""

    conversation: ChatModel
    conversation_task: ResolvedTask
    corrections: ChatModel
    corrections_task: ResolvedTask
    corrections_differs: bool
    """Corrections run on another provider or model than the replies."""


@dataclass(frozen=True, slots=True)
class TaskModel:
    """The chat model an AI task runs on now, and the provider and model it resolved to."""

    model: ChatModel
    task: ResolvedTask


class LlmService:
    def __init__(
        self,
        *,
        repository: LlmConfigRepository,
        chat_models: ChatModelFactory,
        environment: LlmConfig,
        new_id: Callable[[], str] = _new_id,
        warm_up: Callable[[str], Awaitable[None]] | None = None,
    ) -> None:
        """`warm_up`: local mode loads the conversation's local model when a conversation
        starts, so the first reply is not slowed by loading."""
        self._warm_up = warm_up
        self._repository = repository
        self._chat_models = chat_models
        self._environment = environment
        self._new_id = new_id
        self._changes = asyncio.Lock()
        """One change at a time: each reads the settings, changes them and saves them whole, so
        two at once would lose one."""

    @staticmethod
    def presets() -> list[ProviderInfo]:
        return list(PROVIDERS.values())

    async def config(self) -> LlmConfig:
        """Saved settings on top of the environment's provider, or the environment's alone."""
        saved = await self._repository.load()
        if saved is None or (not saved.providers and not saved.tasks):
            return self._environment
        config, dropped = merge_saved(self._environment, saved)
        for task in dropped:
            logger.warning(
                "The saved %s task used a provider that no longer exists: it follows the "
                "defaults until you choose another",
                task,
            )
        return config

    async def view(self) -> LlmSettingsView:
        return to_view(await self.config())

    async def _change(self, change: Callable[[LlmConfig], LlmConfig]) -> LlmSettingsView:
        async with self._changes:
            stored = self._to_store(change(await self.config()))
            await self._repository.save(stored)
        return to_view(self._as_loaded(stored))

    def _to_store(self, config: LlmConfig) -> SavedLlmSettings:
        """What to save. A conversation still on the environment's own assignment is left out,
        so it keeps following `VT_LLM_MODEL` (and the rest of `VT_LLM_*`) after other changes."""
        saved = config.saved()
        if saved.tasks.get("conversation") != self._environment.tasks["conversation"]:
            return saved
        tasks: dict[LlmTask, TaskAssignment] = {
            task: assignment for task, assignment in saved.tasks.items() if task != "conversation"
        }
        return SavedLlmSettings(providers=saved.providers, tasks=tasks)

    def _as_loaded(self, saved: SavedLlmSettings) -> LlmConfig:
        """The settings as the next read will see them (`config`)."""
        if not saved.providers and not saved.tasks:
            return self._environment
        return merge_saved(self._environment, saved)[0]

    async def add_provider(self, create: ProviderCreate) -> LlmSettingsView:
        """Raises `InvalidSettingsError`."""
        return await self._change(lambda config: add_provider(config, create, self._new_id()))

    async def update_provider(self, provider_id: str, update: ProviderUpdate) -> LlmSettingsView:
        """Raises `UnknownProviderError`, `InvalidSettingsError`."""
        return await self._change(lambda config: update_provider(config, provider_id, update))

    async def remove_provider(self, provider_id: str) -> LlmSettingsView:
        """Raises `UnknownProviderError`, `ProviderInUseError`, `InvalidSettingsError`."""
        return await self._change(lambda config: remove_provider(config, provider_id))

    async def assign_task(self, task: LlmTask, update: TaskInput) -> LlmSettingsView:
        """Raises `UnknownProviderError`, `InvalidSettingsError`."""
        return await self._change(lambda config: assign_task(config, task, update))

    async def reset(self) -> LlmSettingsView:
        """Forget everything saved from the UI, keys included: the environment applies again."""
        async with self._changes:
            await self._repository.clear()
        return to_view(self._environment)

    async def list_models(self, connection: ProviderConnection) -> list[str]:
        """Models of a connection that may not be saved yet. Raises `ProviderError`."""
        provider = listing_connection(await self.config(), connection)
        return await self._chat_models(provider).list_models()

    async def provider_models(self, provider_id: str) -> list[str]:
        """Models of a registered provider. Raises `UnknownProviderError`, `ProviderError`."""
        provider = provider_config(await self.config(), provider_id)
        return await self._chat_models(provider).list_models()

    async def test(self, request: TaskTestRequest) -> ConnectionTestResult:
        """Ask for a one-sentence reply and time it. Failures are results, not exceptions.
        Raises `UnknownProviderError`."""
        provider = provider_config(await self.config(), request.provider_id, request.model)
        model = self._chat_models(provider)
        started = time.perf_counter()
        try:
            async with asyncio.timeout(TEST_TIMEOUT_S):
                reply = "".join([chunk async for chunk in model.stream(TEST_PROMPT)])
        except ProviderError as error:
            return ConnectionTestResult(ok=False, error=error.message)
        except TimeoutError:
            return ConnectionTestResult(
                ok=False, error=f"No complete reply within {TEST_TIMEOUT_S:.0f} s."
            )
        latency_ms = round((time.perf_counter() - started) * 1000)
        return ConnectionTestResult(
            ok=True, latency_ms=latency_ms, reply=reply.strip()[:MAX_REPLY_CHARS]
        )

    async def _warm(self, model: str) -> None:
        """Never in the conversation's way: a model that does not load shows in its reply."""
        assert self._warm_up is not None  # noqa: S101 (checked by the caller)
        try:
            await self._warm_up(model)
        except Exception as error:
            logger.warning(
                "Could not load the local model %s ahead of the conversation: %s",
                model,
                getattr(error, "message", error),
            )

    async def task_model(self, task: LlmTask) -> TaskModel:
        """The model `task` uses right now, following the conversation where it does."""
        resolved = resolve_task(await self.config(), task)
        return TaskModel(model=self._chat_models(resolved.config), task=resolved)

    async def session_models(self) -> SessionModels:
        """The models a conversation that starts now uses: changes apply from the next one."""
        config = await self.config()
        conversation = resolve_task(config, "conversation")
        corrections = resolve_task(config, "corrections")
        differs = (corrections.provider_id, corrections.config.model) != (
            conversation.provider_id,
            conversation.config.model,
        )
        conversation_model = self._chat_models(conversation.config)
        if self._warm_up is not None and conversation.provider_id == ENVIRONMENT_PROVIDER_ID:
            await self._warm(conversation.config.model)
        return SessionModels(
            conversation=conversation_model,
            conversation_task=conversation,
            corrections=self._chat_models(corrections.config) if differs else conversation_model,
            corrections_task=corrections,
            corrections_differs=differs,
        )
