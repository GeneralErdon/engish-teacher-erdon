import asyncio
import itertools
import logging
from collections.abc import AsyncIterator, Awaitable, Callable, Sequence
from dataclasses import dataclass, field, replace

import pytest
from pydantic import SecretStr

from vt_api.domain.llm import (
    PROVIDERS,
    ChatMessage,
    InvalidSettingsError,
    LlmConfig,
    ProviderConfig,
    ProviderError,
    ProviderInUseError,
    ResolvedTask,
    SavedLlmSettings,
    TaskAssignment,
    UnknownProviderError,
    environment_config,
)
from vt_api.ports.llm import ChatModel
from vt_api.services import llm as llm_service
from vt_api.services.engines import EngineUnavailable
from vt_api.services.llm import LlmService
from vt_contracts.llm import (
    ENVIRONMENT_PROVIDER_ID,
    LlmSettingsView,
    LlmTask,
    ProviderConnection,
    ProviderCreate,
    RegisteredProviderView,
    TaskInput,
    TaskTestRequest,
    TaskView,
)

ENV_URL = "http://llm:8080/v1"
ENV_MODEL = "gemma-3-4b-it-q4"
ANTHROPIC_URL = "https://api.anthropic.com"
OLLAMA_CLOUD_URL = "https://ollama.com"

# Built, not literals: secret scanners flag key-like literals.
KEY = "fake" * 3 + "3456"
OTHER_KEY = "fake" * 3 + "7890"
ENV_KEY = "envy" * 3 + "2468"

ENVIRONMENT = environment_config(
    kind="openai_compatible", base_url=ENV_URL, model=ENV_MODEL, api_key=SecretStr("")
)
ENVIRONMENT_PROVIDER = RegisteredProviderView(
    id=ENVIRONMENT_PROVIDER_ID,
    name="OpenAI-compatible (environment)",
    kind="openai_compatible",
    base_url=ENV_URL,
    api_key_set=False,
    api_key_hint=None,
    from_environment=True,
)
DEFAULT_TASKS = [
    TaskView(
        task="conversation",
        provider_id=ENVIRONMENT_PROVIDER_ID,
        model=ENV_MODEL,
        same_as_conversation=False,
    ),
    TaskView(task="corrections", provider_id=None, model=None, same_as_conversation=True),
    TaskView(task="notes", provider_id=None, model=None, same_as_conversation=True),
    TaskView(task="material", provider_id=None, model=None, same_as_conversation=True),
]

ANTHROPIC_AT_WORK = ProviderCreate(
    name="Anthropic at work", kind="anthropic", base_url=ANTHROPIC_URL, api_key=KEY
)
OLLAMA_CLOUD = ProviderCreate(
    name="Ollama Cloud", kind="ollama_cloud", base_url=OLLAMA_CLOUD_URL, api_key=OTHER_KEY
)


def _sequential_ids() -> Callable[[], str]:
    """`p1`, `p2`, ...: the ids `LlmService` gives new providers, in a known order."""
    counter = itertools.count(1)
    return lambda: f"p{next(counter)}"


class MemoryRepository:
    def __init__(self) -> None:
        self.saved: SavedLlmSettings | None = None

    async def load(self) -> SavedLlmSettings | None:
        return self.saved

    async def save(self, settings: SavedLlmSettings) -> None:
        self.saved = settings

    async def clear(self) -> None:
        self.saved = None


@dataclass
class ScriptedModel:
    chunks: Sequence[str] = ("Hello", " there! ")
    error: ProviderError | None = None
    delay_s: float = 0.0
    models: Sequence[str] = ("b", "a")

    async def stream(
        self, messages: Sequence[ChatMessage], *, max_tokens: int | None = None
    ) -> AsyncIterator[str]:
        await asyncio.sleep(self.delay_s)
        if self.error:
            raise self.error
        for chunk in self.chunks:
            yield chunk

    async def list_models(self) -> list[str]:
        if self.error:
            raise self.error
        return sorted(self.models)


@dataclass
class ScriptedFactory:
    """Builds a new copy of `model` per call and records the config of each call."""

    model: ScriptedModel = field(default_factory=ScriptedModel)
    calls: list[ProviderConfig] = field(default_factory=list)
    built: list[ScriptedModel] = field(default_factory=list)

    def __call__(self, provider: ProviderConfig) -> ChatModel:
        self.calls.append(provider)
        model = replace(self.model)
        self.built.append(model)
        return model

    def built_for(self, model_name: str) -> ScriptedModel:
        """The one model built for `model_name`."""
        (model,) = [
            built
            for config, built in zip(self.calls, self.built, strict=True)
            if config.model == model_name
        ]
        return model


@pytest.fixture
def repository() -> MemoryRepository:
    return MemoryRepository()


@pytest.fixture
def factory() -> ScriptedFactory:
    return ScriptedFactory()


def _service(
    repository: MemoryRepository, factory: ScriptedFactory, environment: LlmConfig = ENVIRONMENT
) -> LlmService:
    return LlmService(
        repository=repository,
        chat_models=factory,
        environment=environment,
        new_id=_sequential_ids(),
    )


@pytest.fixture
def service(repository: MemoryRepository, factory: ScriptedFactory) -> LlmService:
    return _service(repository, factory)


def test_presets_are_the_catalogue() -> None:
    assert LlmService.presets() == list(PROVIDERS.values())


async def test_environment_applies_until_something_is_saved(service: LlmService) -> None:
    view = await service.view()

    assert view.source == "environment"
    assert view.providers == [ENVIRONMENT_PROVIDER]
    assert view.tasks == DEFAULT_TASKS


async def test_a_new_provider_is_saved_without_the_environment_provider(
    repository: MemoryRepository, factory: ScriptedFactory
) -> None:
    """The environment's key stays in the environment."""
    environment = environment_config(
        kind="openai_compatible", base_url=ENV_URL, model=ENV_MODEL, api_key=SecretStr(ENV_KEY)
    )
    service = _service(repository, factory, environment)

    view = await service.add_provider(ANTHROPIC_AT_WORK)

    assert view.source == "saved"
    assert [p.id for p in view.providers] == [ENVIRONMENT_PROVIDER_ID, "p1"]
    assert view == await service.view()
    assert repository.saved is not None
    assert [(p.id, p.api_key.get_secret_value()) for p in repository.saved.providers] == [
        ("p1", KEY)
    ]


async def test_add_provider_rejects_a_missing_required_key(
    service: LlmService, repository: MemoryRepository
) -> None:
    create = ProviderCreate(name="OpenAI", kind="openai", base_url="https://api.openai.com/v1")

    with pytest.raises(InvalidSettingsError, match=r"^OpenAI needs an API key\.$"):
        await service.add_provider(create)

    assert repository.saved is None


async def test_session_models_builds_one_model_per_task(
    service: LlmService, factory: ScriptedFactory
) -> None:
    """One key, entered once, serves two models of the same provider."""
    await service.add_provider(ANTHROPIC_AT_WORK)
    await service.assign_task("conversation", TaskInput(provider_id="p1", model="sonnet"))
    await service.assign_task("corrections", TaskInput(provider_id="p1", model="haiku"))

    models = await service.session_models()

    assert sorted(config.model for config in factory.calls) == ["haiku", "sonnet"]
    assert [config.api_key.get_secret_value() for config in factory.calls] == [KEY, KEY]
    assert models.conversation is factory.built_for("sonnet")
    assert models.corrections is factory.built_for("haiku")
    assert models.conversation_task == ResolvedTask(
        "p1",
        "Anthropic at work",
        ProviderConfig("anthropic", ANTHROPIC_URL, "sonnet", SecretStr(KEY)),
    )
    assert models.corrections_task == ResolvedTask(
        "p1",
        "Anthropic at work",
        ProviderConfig("anthropic", ANTHROPIC_URL, "haiku", SecretStr(KEY)),
    )
    assert models.corrections_differs is True


@pytest.mark.parametrize(
    "corrections",
    [
        pytest.param(TaskInput(same_as_conversation=True), id="same-as-conversation"),
        pytest.param(TaskInput(provider_id="p1", model="sonnet"), id="same-pair-chosen"),
        pytest.param(None, id="nothing-saved"),
    ],
)
async def test_session_models_same_pair(
    service: LlmService, factory: ScriptedFactory, corrections: TaskInput | None
) -> None:
    if corrections is not None:
        await service.add_provider(ANTHROPIC_AT_WORK)
        await service.assign_task("conversation", TaskInput(provider_id="p1", model="sonnet"))
        await service.assign_task("corrections", corrections)

    models = await service.session_models()

    assert models.corrections_differs is False
    assert models.corrections_task == models.conversation_task
    assert {config.model for config in factory.calls} == {models.conversation_task.config.model}


async def test_session_models_differ_by_provider_alone(service: LlmService) -> None:
    """The same model name on two providers is two pairs."""
    await service.add_provider(ANTHROPIC_AT_WORK)
    await service.add_provider(OLLAMA_CLOUD)
    await service.assign_task("conversation", TaskInput(provider_id="p1", model="shared"))
    await service.assign_task("corrections", TaskInput(provider_id="p2", model="shared"))

    models = await service.session_models()

    assert models.corrections_differs is True
    assert models.corrections_task.provider_id == "p2"


# ---------------------------------------------------------------- local mode: the warm-up

LOCAL_URL = "http://127.0.0.1:41234/v1"
LOCAL_KEY = "rout" * 3 + "1357"
LOCAL_MODEL = "gemma-3-4b-it"
THIS_COMPUTER = environment_config(
    kind="openai_compatible",
    base_url=LOCAL_URL,
    model=LOCAL_MODEL,
    api_key=SecretStr(LOCAL_KEY),
    name="This computer",
)
"""The environment's provider in local mode: the router, with chat-medium's alias."""


class WarmUps:
    """The local models each conversation's start asked the router to load; `error` makes the
    warm-up fail as the router would."""

    def __init__(self) -> None:
        self.models: list[str] = []
        self.error: Exception | None = None

    async def __call__(self, model: str) -> None:
        await asyncio.sleep(0)  # an HTTP call
        self.models.append(model)
        if self.error is not None:
            raise self.error


@pytest.fixture
def warm_ups() -> WarmUps:
    return WarmUps()


@pytest.fixture
def local_service(
    repository: MemoryRepository, factory: ScriptedFactory, warm_ups: WarmUps
) -> LlmService:
    return LlmService(
        repository=repository,
        chat_models=factory,
        environment=THIS_COMPUTER,
        new_id=_sequential_ids(),
        warm_up=warm_ups,
    )


async def test_session_models_warms_up_the_local_model(
    local_service: LlmService, warm_ups: WarmUps
) -> None:
    """Spec: "When a conversation starts on a local model, the api asks the router to load it,
    so the first reply is not slowed by loading." Each start asks: the router may have dropped
    it for another since."""
    models = await local_service.session_models()

    assert warm_ups.models == [LOCAL_MODEL]
    assert (models.conversation_task.provider_id, models.conversation_task.provider_name) == (
        ENVIRONMENT_PROVIDER_ID,
        "This computer",
    )

    await local_service.assign_task(
        "conversation", TaskInput(provider_id=ENVIRONMENT_PROVIDER_ID, model="gemma-3-12b-it")
    )
    await local_service.session_models()
    await local_service.session_models()

    assert warm_ups.models == [LOCAL_MODEL, "gemma-3-12b-it", "gemma-3-12b-it"]


async def test_a_conversation_on_a_saved_provider_warms_up_nothing(
    local_service: LlmService, warm_ups: WarmUps
) -> None:
    """The learner picked an API at first run: no local model to load."""
    await local_service.add_provider(ANTHROPIC_AT_WORK)
    await local_service.assign_task("conversation", TaskInput(provider_id="p1", model="sonnet"))

    models = await local_service.session_models()

    assert models.conversation_task.provider_id == "p1"
    assert warm_ups.models == []


async def test_other_tasks_do_not_warm_up(local_service: LlmService, warm_ups: WarmUps) -> None:
    """Only a conversation's start loads ahead: the note-taker's calls load on demand."""
    await local_service.task_model("notes")

    assert warm_ups.models == []


@pytest.mark.parametrize(
    "error",
    [
        pytest.param(
            ProviderError(
                "unavailable", "The provider failed (HTTP 500): model name=x failed to load"
            ),
            id="load-error",
        ),
        pytest.param(
            EngineUnavailable(
                "router", "router could not start (llama-server): Exec format error."
            ),
            id="router-down",
        ),
        pytest.param(RuntimeError("an unexpected failure"), id="any-exception"),
    ],
)
async def test_warm_up_failure_does_not_block_the_conversation(
    local_service: LlmService,
    factory: ScriptedFactory,
    warm_ups: WarmUps,
    caplog: pytest.LogCaptureFixture,
    error: Exception,
) -> None:
    """Review Focus 3: a model too big for the GPU, or a router that is down. The conversation
    still starts, and its replies show the provider's error themselves; the warm-up's failure
    is logged, never raised."""
    warm_ups.error = error

    with caplog.at_level(logging.WARNING, logger=llm_service.__name__):
        models = await local_service.session_models()

    assert warm_ups.models == [LOCAL_MODEL]
    assert models.conversation is factory.built_for(LOCAL_MODEL)
    assert "".join([chunk async for chunk in models.conversation.stream(llm_service.TEST_PROMPT)])
    warnings = [
        record
        for record in caplog.records
        if record.name == llm_service.__name__ and record.levelno >= logging.WARNING
    ]
    assert len(warnings) == 1
    assert LOCAL_MODEL in warnings[0].getMessage()


async def test_task_model_follows_conversation(
    service: LlmService, factory: ScriptedFactory
) -> None:
    """With nothing saved, Notes runs where the conversation runs: the environment's provider
    and `VT_LLM_MODEL`. Assigned to a registered provider, it runs there, with that provider's
    key; the change applies from the next call."""
    default = await service.task_model("notes")

    assert default.task.provider_id == ENVIRONMENT_PROVIDER_ID
    assert default.task.config.model == ENV_MODEL
    assert default.model is factory.built_for(ENV_MODEL)

    await service.add_provider(ANTHROPIC_AT_WORK)
    await service.assign_task("notes", TaskInput(provider_id="p1", model="haiku"))
    assigned = await service.task_model("notes")

    assert assigned.task == ResolvedTask(
        "p1",
        "Anthropic at work",
        ProviderConfig("anthropic", ANTHROPIC_URL, "haiku", SecretStr(KEY)),
    )
    assert assigned.model is factory.built_for("haiku")


@pytest.mark.parametrize("task", ["notes", "material"])
async def test_task_model_follows_a_conversation_moved_elsewhere(
    service: LlmService, factory: ScriptedFactory, task: LlmTask
) -> None:
    """A task left on "Same as conversation" follows it wherever it goes, with one model."""
    await service.add_provider(ANTHROPIC_AT_WORK)
    await service.assign_task("conversation", TaskInput(provider_id="p1", model="sonnet"))

    resolved = await service.task_model(task)

    assert resolved.task == ResolvedTask(
        "p1",
        "Anthropic at work",
        ProviderConfig("anthropic", ANTHROPIC_URL, "sonnet", SecretStr(KEY)),
    )
    assert factory.calls == [resolved.task.config]
    assert resolved.model is factory.built[0]


async def test_task_model_of_one_task_ignores_the_others(service: LlmService) -> None:
    """Material on its own provider does not move Notes, which still follows the conversation."""
    await service.add_provider(OLLAMA_CLOUD)
    await service.assign_task("material", TaskInput(provider_id="p1", model="gpt-oss:120b"))

    notes = await service.task_model("notes")
    material = await service.task_model("material")

    assert (notes.task.provider_id, notes.task.config.model) == (ENVIRONMENT_PROVIDER_ID, ENV_MODEL)
    assert (material.task.provider_id, material.task.config.model) == ("p1", "gpt-oss:120b")


@pytest.mark.parametrize("task", ["notes", "material"])
async def test_task_model_of_a_task_whose_provider_is_gone_follows_the_conversation(
    service: LlmService,
    repository: MemoryRepository,
    caplog: pytest.LogCaptureFixture,
    task: LlmTask,
) -> None:
    """A saved row pointing at a provider that is no longer there (deleted from another
    window, a hand-edited database) is not an error for the worker: the task follows the
    conversation, with the same warning every other read gives."""
    repository.saved = SavedLlmSettings(providers=(), tasks={task: TaskAssignment("gone", "m")})

    with caplog.at_level(logging.WARNING, logger=llm_service.__name__):
        resolved = await service.task_model(task)

    assert (resolved.task.provider_id, resolved.task.config.model) == (
        ENVIRONMENT_PROVIDER_ID,
        ENV_MODEL,
    )
    messages = [r.getMessage() for r in caplog.records if r.levelno >= logging.WARNING]
    assert len(messages) == 1
    assert task in messages[0]


async def test_a_provider_notes_runs_on_is_kept_until_notes_moves(service: LlmService) -> None:
    """Deleting the provider Notes runs on is refused while Notes uses it; once Notes is back on
    "Same as conversation", the provider can go and Notes runs on the conversation's."""
    await service.add_provider(ANTHROPIC_AT_WORK)
    await service.assign_task("notes", TaskInput(provider_id="p1", model="haiku"))

    with pytest.raises(ProviderInUseError):
        await service.remove_provider("p1")
    assert (await service.task_model("notes")).task.provider_id == "p1"

    await service.assign_task("notes", TaskInput(same_as_conversation=True))
    await service.remove_provider("p1")

    moved = await service.task_model("notes")
    assert (moved.task.provider_id, moved.task.config.model) == (ENVIRONMENT_PROVIDER_ID, ENV_MODEL)


@pytest.mark.parametrize(
    ("task", "pick"),
    [
        pytest.param("conversation", lambda m: m.conversation_task, id="conversation"),
        pytest.param("corrections", lambda m: m.corrections_task, id="corrections"),
    ],
)
async def test_task_model_agrees_with_session_models(
    service: LlmService, task: LlmTask, pick: Callable[[llm_service.SessionModels], ResolvedTask]
) -> None:
    """One rule resolves every task: what a conversation runs on is what `task_model` says."""
    await service.add_provider(ANTHROPIC_AT_WORK)
    await service.assign_task("conversation", TaskInput(provider_id="p1", model="sonnet"))
    await service.assign_task("corrections", TaskInput(provider_id="p1", model="haiku"))

    assert (await service.task_model(task)).task == pick(await service.session_models())


async def test_task_model_builds_a_model_on_each_call(
    service: LlmService, factory: ScriptedFactory
) -> None:
    """Nothing is cached: a change in Settings reaches the worker's next call."""
    await service.task_model("notes")
    await service.task_model("notes")

    assert len(factory.calls) == 2
    assert factory.built[0] is not factory.built[1]


async def test_task_model_never_shows_the_key(service: LlmService) -> None:
    """The worker logs and reports what it ran on; the key must not come along."""
    await service.add_provider(ANTHROPIC_AT_WORK)
    await service.assign_task("notes", TaskInput(provider_id="p1", model="haiku"))

    resolved = await service.task_model("notes")

    assert resolved.task.config.api_key.get_secret_value() == KEY
    assert KEY not in repr(resolved)
    assert KEY not in str(resolved.task)


async def test_provider_models_use_the_saved_key(
    service: LlmService, factory: ScriptedFactory
) -> None:
    await service.add_provider(ANTHROPIC_AT_WORK)

    models = await service.provider_models("p1")

    assert models == ["a", "b"]
    assert factory.calls == [ProviderConfig("anthropic", ANTHROPIC_URL, "", SecretStr(KEY))]


async def test_an_unsaved_connection_reuses_the_key_of_its_provider(
    service: LlmService, factory: ScriptedFactory
) -> None:
    await service.add_provider(ANTHROPIC_AT_WORK)

    await service.list_models(
        ProviderConnection(kind="anthropic", base_url=ANTHROPIC_URL, provider_id="p1")
    )
    await service.list_models(ProviderConnection(kind="anthropic", base_url=ANTHROPIC_URL))

    assert [config.api_key.get_secret_value() for config in factory.calls] == [KEY, ""]


async def test_test_uses_the_saved_key_of_that_provider(
    service: LlmService, factory: ScriptedFactory
) -> None:
    await service.add_provider(ANTHROPIC_AT_WORK)
    await service.add_provider(OLLAMA_CLOUD)
    before = await service.view()

    result = await service.test(TaskTestRequest(provider_id="p2", model="gpt-oss:120b"))

    assert result.ok is True
    assert result.reply == "Hello there!"
    assert result.latency_ms is not None
    assert factory.calls == [
        ProviderConfig("ollama_cloud", OLLAMA_CLOUD_URL, "gpt-oss:120b", SecretStr(OTHER_KEY))
    ]
    assert await service.view() == before  # testing saves nothing


async def test_test_of_an_unknown_provider_raises(service: LlmService) -> None:
    with pytest.raises(UnknownProviderError, match=r"^No provider with id p9\.$"):
        await service.test(TaskTestRequest(provider_id="p9", model="m"))


async def test_connection_test_reports_provider_errors(
    service: LlmService, factory: ScriptedFactory
) -> None:
    factory.model.error = ProviderError("auth", "The provider rejected the API key (HTTP 401).")

    result = await service.test(TaskTestRequest(provider_id=ENVIRONMENT_PROVIDER_ID, model="m"))

    assert result.ok is False
    assert result.error == "The provider rejected the API key (HTTP 401)."


async def test_connection_test_gives_up_on_slow_models(
    service: LlmService, factory: ScriptedFactory, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(llm_service, "TEST_TIMEOUT_S", 0.01)
    factory.model.delay_s = 1.0

    result = await service.test(TaskTestRequest(provider_id=ENVIRONMENT_PROVIDER_ID, model="m"))

    assert result.ok is False
    assert result.error is not None
    assert "No complete reply" in result.error


async def test_reset_forgets_providers_keys_and_tasks(
    service: LlmService, repository: MemoryRepository
) -> None:
    await service.add_provider(ANTHROPIC_AT_WORK)
    await service.assign_task("conversation", TaskInput(provider_id="p1", model="sonnet"))
    await service.assign_task("corrections", TaskInput(provider_id="p1", model="haiku"))

    reset = await service.reset()

    assert reset.source == "environment"
    assert reset.providers == [ENVIRONMENT_PROVIDER]
    assert reset.tasks == DEFAULT_TASKS
    assert repository.saved is None
    assert await service.view() == reset
    with pytest.raises(UnknownProviderError):
        await service.provider_models("p1")


async def test_tasks_whose_provider_is_gone_are_dropped_with_a_warning(
    service: LlmService, repository: MemoryRepository, caplog: pytest.LogCaptureFixture
) -> None:
    repository.saved = SavedLlmSettings(
        providers=(), tasks={"corrections": TaskAssignment("gone", "haiku")}
    )

    with caplog.at_level(logging.WARNING):
        config = await service.config()

    assert dict(config.tasks) == dict(ENVIRONMENT.tasks)
    warnings = [r for r in caplog.records if r.levelno == logging.WARNING]
    assert len(warnings) == 1
    assert "corrections" in warnings[0].getMessage().casefold()


async def test_a_dangling_task_warns_once_per_read(
    service: LlmService, repository: MemoryRepository, caplog: pytest.LogCaptureFixture
) -> None:
    """One warning each time the settings are read, whatever reads them: not one per task
    resolved, and not zero after the first time."""
    repository.saved = SavedLlmSettings(
        providers=(), tasks={"corrections": TaskAssignment("gone", "haiku")}
    )

    with caplog.at_level(logging.DEBUG, logger=llm_service.__name__):
        await service.config()
        await service.view()
        await service.session_models()
        await service.test(TaskTestRequest(provider_id=ENVIRONMENT_PROVIDER_ID, model="m"))

    warnings = [r for r in caplog.records if r.levelno >= logging.WARNING]
    assert len(warnings) == 4
    assert all("corrections" in r.getMessage() for r in warnings)


async def test_each_dangling_task_warns_on_its_own(
    service: LlmService, repository: MemoryRepository, caplog: pytest.LogCaptureFixture
) -> None:
    repository.saved = SavedLlmSettings(
        providers=(),
        tasks={
            "conversation": TaskAssignment("gone", "sonnet"),
            "corrections": TaskAssignment("gone", "haiku"),
        },
    )

    with caplog.at_level(logging.WARNING, logger=llm_service.__name__):
        config = await service.config()

    assert dict(config.tasks) == dict(ENVIRONMENT.tasks)  # the conversation is the environment's
    messages = [r.getMessage() for r in caplog.records if r.levelno >= logging.WARNING]
    assert len(messages) == 2
    assert ["conversation" in m for m in messages] == [True, False]
    assert ["corrections" in m for m in messages] == [False, True]


async def test_the_next_change_saves_the_settings_without_the_dangling_task(
    service: LlmService, repository: MemoryRepository, caplog: pytest.LogCaptureFixture
) -> None:
    repository.saved = SavedLlmSettings(
        providers=(), tasks={"corrections": TaskAssignment("gone", "haiku")}
    )
    await service.add_provider(ANTHROPIC_AT_WORK)  # warns once, then saves without the task
    caplog.clear()

    with caplog.at_level(logging.WARNING, logger=llm_service.__name__):
        view = await service.view()

    assert repository.saved is not None
    assert "corrections" not in repository.saved.tasks
    assert view.tasks[1].same_as_conversation is True
    assert [r for r in caplog.records if r.levelno >= logging.WARNING] == []


class YieldingRepository(MemoryRepository):
    """Lets other requests run between reading the settings and saving them, as a real
    database does (each call goes to a worker thread)."""

    async def load(self) -> SavedLlmSettings | None:
        saved = self.saved
        await asyncio.sleep(0)
        return saved

    async def save(self, settings: SavedLlmSettings) -> None:
        await asyncio.sleep(0)
        self.saved = settings


async def test_changes_made_at_once_are_all_kept(factory: ScriptedFactory) -> None:
    repository = YieldingRepository()
    service = _service(repository, factory)

    await asyncio.gather(
        service.add_provider(ANTHROPIC_AT_WORK),
        service.add_provider(OLLAMA_CLOUD),
        service.assign_task(
            "corrections", TaskInput(provider_id=ENVIRONMENT_PROVIDER_ID, model="m")
        ),
    )

    view = await service.view()
    assert sorted(p.name for p in view.providers if not p.from_environment) == [
        "Anthropic at work",
        "Ollama Cloud",
    ]
    assert view.tasks[1] == TaskView(
        task="corrections",
        provider_id=ENVIRONMENT_PROVIDER_ID,
        model="m",
        same_as_conversation=False,
    )


async def test_a_name_taken_at_the_same_moment_is_a_duplicate(factory: ScriptedFactory) -> None:
    repository = YieldingRepository()
    service = _service(repository, factory)
    again = ANTHROPIC_AT_WORK.model_copy(update={"name": "ANTHROPIC AT WORK"})

    results = await asyncio.gather(
        service.add_provider(ANTHROPIC_AT_WORK), service.add_provider(again), return_exceptions=True
    )

    assert [type(result) for result in results].count(InvalidSettingsError) == 1
    assert len((await service.view()).providers) == 2


# ---------------------------------------------------------------- the environment's default

NEW_ENV_MODEL = "qwen3-8b-q4"
"""`VT_LLM_MODEL` after the learner changes `.env` and starts the api again."""
NEW_ENVIRONMENT = environment_config(
    kind="openai_compatible", base_url=ENV_URL, model=NEW_ENV_MODEL, api_key=SecretStr("")
)


def _stored_conversation(repository: MemoryRepository) -> TaskAssignment | None:
    """The conversation's assignment as the repository holds it; `None` when it holds none."""
    return None if repository.saved is None else repository.saved.tasks.get("conversation")


async def _conversation_after_a_restart(
    repository: MemoryRepository, factory: ScriptedFactory
) -> tuple[ResolvedTask, TaskView]:
    """What the next conversation runs on, and what the settings show, once the api starts again
    with `NEW_ENVIRONMENT` on the same saved settings."""
    restarted = _service(repository, factory, NEW_ENVIRONMENT)
    models = await restarted.session_models()
    return models.conversation_task, (await restarted.view()).tasks[0]


ON_THE_NEW_ENVIRONMENT = (
    ResolvedTask(
        ENVIRONMENT_PROVIDER_ID,
        "OpenAI-compatible (environment)",
        ProviderConfig("openai_compatible", ENV_URL, NEW_ENV_MODEL, SecretStr("")),
    ),
    TaskView(
        task="conversation",
        provider_id=ENVIRONMENT_PROVIDER_ID,
        model=NEW_ENV_MODEL,
        same_as_conversation=False,
    ),
)


@pytest.mark.parametrize(
    "first_change",
    [
        pytest.param(lambda service: service.add_provider(ANTHROPIC_AT_WORK), id="add-a-provider"),
        pytest.param(
            lambda service: service.assign_task(
                "corrections", TaskInput(provider_id=ENVIRONMENT_PROVIDER_ID, model="small")
            ),
            id="corrections-on-another-model",
        ),
        pytest.param(
            lambda service: service.assign_task(
                "corrections", TaskInput(same_as_conversation=True)
            ),
            id="corrections-follow",
        ),
    ],
)
async def test_a_first_change_stores_no_conversation_task(
    service: LlmService,
    repository: MemoryRepository,
    factory: ScriptedFactory,
    first_change: Callable[[LlmService], Awaitable[LlmSettingsView]],
) -> None:
    """With nothing saved, the conversation runs on the environment's provider and model. A
    first change of any other kind leaves it there: it does not tie the conversation to today's
    `VT_LLM_MODEL`, so a new one in `.env` applies after a restart."""
    view = await first_change(service)

    assert view.tasks[0] == DEFAULT_TASKS[0]  # shown as before
    assert repository.saved is not None
    assert _stored_conversation(repository) is None
    assert await _conversation_after_a_restart(repository, factory) == ON_THE_NEW_ENVIRONMENT


async def test_the_conversation_follows_vt_llm_model_with_corrections_in_the_cloud(
    service: LlmService, repository: MemoryRepository, factory: ScriptedFactory
) -> None:
    """The spec's GPU-offload case: Conversation stays on the environment's provider, Corrections
    go to the cloud. When `VT_LLM_MODEL` changes, the conversation runs on the new model, not
    on the old one (which the local server may no longer serve); Corrections stay where they
    were put."""
    await service.add_provider(OLLAMA_CLOUD)
    view = await service.assign_task(
        "corrections", TaskInput(provider_id="p1", model="gpt-oss:120b")
    )

    assert view.tasks[0] == DEFAULT_TASKS[0]
    assert repository.saved is not None
    assert dict(repository.saved.tasks) == {"corrections": TaskAssignment("p1", "gpt-oss:120b")}

    restarted = _service(repository, factory, NEW_ENVIRONMENT)
    models = await restarted.session_models()
    assert models.conversation_task == ON_THE_NEW_ENVIRONMENT[0]
    assert models.corrections_task.provider_id == "p1"
    assert models.corrections_task.config.model == "gpt-oss:120b"
    assert (await restarted.view()).tasks == [
        ON_THE_NEW_ENVIRONMENT[1],
        TaskView(
            task="corrections", provider_id="p1", model="gpt-oss:120b", same_as_conversation=False
        ),
        *DEFAULT_TASKS[2:],
    ]


@pytest.mark.parametrize(
    "before",
    [
        pytest.param(None, id="nothing-saved"),
        pytest.param(TaskAssignment("p1", "sonnet"), id="from-another-provider"),
        pytest.param(
            TaskAssignment(ENVIRONMENT_PROVIDER_ID, "qwen3:8b"), id="from-another-environment-model"
        ),
    ],
)
async def test_choosing_the_environment_default_for_the_conversation_stores_no_conversation_task(
    service: LlmService,
    repository: MemoryRepository,
    factory: ScriptedFactory,
    before: TaskAssignment | None,
) -> None:
    """Choosing the environment's provider with `VT_LLM_MODEL` is choosing the default: what is
    saved holds no conversation task, so the default keeps following the environment."""
    if before is not None:
        await service.add_provider(ANTHROPIC_AT_WORK)
        await service.assign_task(
            "conversation", TaskInput(provider_id=before.provider_id, model=before.model)
        )
        assert _stored_conversation(repository) == before

    view = await service.assign_task(
        "conversation", TaskInput(provider_id=ENVIRONMENT_PROVIDER_ID, model=ENV_MODEL)
    )

    assert view.tasks[0] == DEFAULT_TASKS[0]
    assert view == await service.view()
    assert _stored_conversation(repository) is None
    assert await _conversation_after_a_restart(repository, factory) == ON_THE_NEW_ENVIRONMENT


async def test_the_environment_provider_with_another_model_is_stored(
    service: LlmService, repository: MemoryRepository, factory: ScriptedFactory
) -> None:
    """Another model on the environment's provider is a choice: it stays after `VT_LLM_MODEL`
    changes."""
    view = await service.assign_task(
        "conversation", TaskInput(provider_id=ENVIRONMENT_PROVIDER_ID, model="qwen3:8b")
    )

    chosen = TaskView(
        task="conversation",
        provider_id=ENVIRONMENT_PROVIDER_ID,
        model="qwen3:8b",
        same_as_conversation=False,
    )
    assert view.tasks[0] == chosen
    assert _stored_conversation(repository) == TaskAssignment(ENVIRONMENT_PROVIDER_ID, "qwen3:8b")
    task, shown = await _conversation_after_a_restart(repository, factory)
    assert (task.provider_id, task.config.model) == (ENVIRONMENT_PROVIDER_ID, "qwen3:8b")
    assert shown == chosen


async def test_corrections_on_the_environment_default_are_stored(
    service: LlmService, repository: MemoryRepository
) -> None:
    """Only the conversation is left out at the default. Corrections left out would follow the
    conversation instead, here on another provider."""
    await service.add_provider(ANTHROPIC_AT_WORK)
    await service.assign_task("conversation", TaskInput(provider_id="p1", model="sonnet"))

    view = await service.assign_task(
        "corrections", TaskInput(provider_id=ENVIRONMENT_PROVIDER_ID, model=ENV_MODEL)
    )

    assert view.tasks[1] == TaskView(
        task="corrections",
        provider_id=ENVIRONMENT_PROVIDER_ID,
        model=ENV_MODEL,
        same_as_conversation=False,
    )
    assert repository.saved is not None
    assert dict(repository.saved.tasks) == {
        "conversation": TaskAssignment("p1", "sonnet"),
        "corrections": TaskAssignment(ENVIRONMENT_PROVIDER_ID, ENV_MODEL),
    }
