from collections.abc import Callable, Mapping
from dataclasses import replace

import pytest
from hypothesis import settings
from hypothesis import strategies as st
from hypothesis.stateful import (
    RuleBasedStateMachine,
    invariant,
    precondition,
    rule,
    run_state_machine_as_test,
)
from pydantic import SecretStr

from vt_api.domain.llm import (
    PROVIDERS,
    InvalidSettingsError,
    LlmConfig,
    ProviderConfig,
    ProviderInUseError,
    RegisteredProvider,
    ResolvedTask,
    SavedLlmSettings,
    TaskAssignment,
    UnknownProviderError,
    add_provider,
    assign_task,
    environment_config,
    listing_connection,
    merge_saved,
    provider_config,
    remove_provider,
    resolve_task,
    to_view,
    update_provider,
)
from vt_contracts.llm import (
    ENVIRONMENT_PROVIDER_ID,
    LLM_TASKS,
    LlmTask,
    ProviderConnection,
    ProviderCreate,
    ProviderKind,
    ProviderUpdate,
    RegisteredProviderView,
    TaskInput,
    TaskView,
)

ENV_URL = "http://llm:8080/v1"
ENV_MODEL = "gemma-3-4b-it-q4"
ANTHROPIC_URL = "https://api.anthropic.com"
OPENAI_URL = "https://api.openai.com/v1"
PROXY_URL = "https://proxy.example"
HOME_URL = "http://localhost:8080/v1"
LAN_URL = "http://192.168.1.20:8080/v1"
ROUTER_URL = "https://openrouter.ai/api/v1"
OLLAMA_URL = "http://localhost:11434"

# Built, not literals: secret scanners flag key-like literals.
KEY = "fake" * 3 + "3456"
OTHER_KEY = "fake" * 3 + "7890"
ENV_KEY = "envy" * 3 + "2468"
SHORT_KEY = "fake" + "123"

READ_ONLY = (
    "The environment's provider comes from the VT_LLM_* variables and cannot be changed here."
)


def _environment(api_key: str = "") -> LlmConfig:
    return environment_config(
        kind="openai_compatible", base_url=ENV_URL, model=ENV_MODEL, api_key=SecretStr(api_key)
    )


def _add(
    config: LlmConfig,
    provider_id: str,
    name: str,
    kind: ProviderKind,
    base_url: str,
    api_key: str | None = None,
) -> LlmConfig:
    create = ProviderCreate(name=name, kind=kind, base_url=base_url, api_key=api_key)
    return add_provider(config, create, provider_id)


def _use(config: LlmConfig, task: LlmTask, provider_id: str, model: str) -> LlmConfig:
    return assign_task(config, task, TaskInput(provider_id=provider_id, model=model))


def _with_work() -> LlmConfig:
    return _add(_environment(), "work", "Anthropic at work", "anthropic", ANTHROPIC_URL, KEY)


type Snapshot = tuple[
    list[tuple[str, RegisteredProvider]], list[tuple[LlmTask, TaskAssignment]], str
]


def _snapshot(config: LlmConfig) -> Snapshot:
    """Everything a config holds, in order: `dict` equality alone ignores order."""
    return list(config.providers.items()), list(config.tasks.items()), config.source


# --------------------------------------------------------------------------- the catalogue


def test_catalogue_covers_every_kind_with_a_consistent_preset() -> None:
    assert list(PROVIDERS) == [
        "ollama",
        "ollama_cloud",
        "openai",
        "anthropic",
        "gemini",
        "openai_compatible",
        "anthropic_compatible",
    ]
    for kind, info in PROVIDERS.items():
        assert info.kind == kind
        assert not info.default_base_url.endswith("/")
        # A provider that issues keys says where to get one.
        assert (info.api_key == "required") == (info.api_key_url is not None)


# --------------------------------------------------------------------------- the environment


def test_environment_config_is_a_read_only_registry_entry() -> None:
    config = environment_config(
        kind="openai_compatible",
        base_url=ENV_URL + "/",
        model=ENV_MODEL,
        api_key=SecretStr(ENV_KEY),
    )

    assert list(config.providers) == [ENVIRONMENT_PROVIDER_ID]
    assert config.providers[ENVIRONMENT_PROVIDER_ID] == RegisteredProvider(
        id="environment",
        name="OpenAI-compatible (environment)",
        kind="openai_compatible",
        base_url=ENV_URL,
        api_key=SecretStr(ENV_KEY),
        from_environment=True,
    )
    assert config.tasks == {"conversation": TaskAssignment("environment", ENV_MODEL)}
    assert config.source == "environment"
    # Its key never reaches the database.
    assert config.saved().providers == ()


def test_environment_provider_is_read_only() -> None:
    # Conversation uses the environment's provider here, yet the read-only rule wins: through
    # the API this is a 422, never a 409 (Review Focus 4).
    config = _environment(ENV_KEY)
    unchanged = ProviderUpdate(name="OpenAI-compatible (environment)", base_url=ENV_URL)

    with pytest.raises(InvalidSettingsError) as updating:
        update_provider(config, "environment", unchanged)
    with pytest.raises(InvalidSettingsError) as removing:
        remove_provider(config, "environment")

    for raised in (updating, removing):
        assert str(raised.value) == READ_ONLY
        assert not isinstance(raised.value, ProviderInUseError)

    # Also when no task uses it.
    moved = _use(_with_work(), "conversation", "work", "sonnet")
    with pytest.raises(InvalidSettingsError) as raised:
        remove_provider(moved, "environment")
    assert str(raised.value) == READ_ONLY


def test_saved_settings_never_hold_the_environment_provider() -> None:
    environment = _environment(ENV_KEY)
    config = _add(environment, "work", "Anthropic at work", "anthropic", ANTHROPIC_URL, KEY)
    config = _use(config, "corrections", "work", "haiku")

    saved = config.saved()

    assert saved.providers == (config.providers["work"],)
    assert ENV_KEY not in {p.api_key.get_secret_value() for p in saved.providers}
    # Tasks may point at the environment's provider; only the provider itself stays out.
    assert saved.tasks == {
        "conversation": TaskAssignment("environment", ENV_MODEL),
        "corrections": TaskAssignment("work", "haiku"),
    }
    assert merge_saved(environment, saved) == (config, [])


@pytest.mark.parametrize("kind", list(PROVIDERS))
def test_environment_entry_is_named_after_any_preset(kind: ProviderKind) -> None:
    config = environment_config(kind=kind, base_url=ENV_URL, model=ENV_MODEL, api_key=SecretStr(""))

    [entry] = to_view(config).providers

    assert entry.id == ENVIRONMENT_PROVIDER_ID
    assert entry.name == f"{PROVIDERS[kind].label} (environment)"
    assert entry.kind == kind
    assert entry.from_environment is True


LOCAL_ROUTER_URL = "http://127.0.0.1:41234/v1"
"""The all-in-one app's router (llama.cpp), on a random loopback port."""


def test_environment_config_name() -> None:
    """Local mode names the environment's provider "This computer" (spec: "The chat model");
    without a name it keeps today's "<preset> (environment)"."""
    config = environment_config(
        kind="openai_compatible",
        base_url=LOCAL_ROUTER_URL + "/",
        model="gemma-3-4b-it",
        api_key=SecretStr(ENV_KEY),
        name="This computer",
    )

    assert config.providers == {
        ENVIRONMENT_PROVIDER_ID: RegisteredProvider(
            id=ENVIRONMENT_PROVIDER_ID,
            name="This computer",
            kind="openai_compatible",
            base_url=LOCAL_ROUTER_URL,
            api_key=SecretStr(ENV_KEY),
            from_environment=True,
        )
    }
    assert config.tasks == {
        "conversation": TaskAssignment(ENVIRONMENT_PROVIDER_ID, "gemma-3-4b-it")
    }
    assert config.source == "environment"
    [entry] = to_view(config).providers
    assert (entry.name, entry.from_environment) == ("This computer", True)
    # Its key (the router's, new at every start) never reaches the database.
    assert config.saved().providers == ()

    # Names stay unique across the registry: no saved provider can take it.
    with pytest.raises(InvalidSettingsError) as adding:
        _add(config, "home", "this computer", "openai_compatible", HOME_URL)
    assert str(adding.value) == "A provider named this computer already exists."

    unnamed = environment_config(
        kind="openai_compatible",
        base_url=ENV_URL,
        model=ENV_MODEL,
        api_key=SecretStr(""),
        name=None,
    )
    assert unnamed.providers[ENVIRONMENT_PROVIDER_ID].name == "OpenAI-compatible (environment)"
    assert unnamed == _environment()


def test_environment_view_has_conversation_on_it_and_corrections_following() -> None:
    # Global Constraints: Corrections, Notes and Material default to "Same as conversation".
    view = to_view(_environment())

    assert view.source == "environment"
    assert view.tasks == [
        TaskView(
            task="conversation",
            provider_id="environment",
            model=ENV_MODEL,
            same_as_conversation=False,
        ),
        TaskView(task="corrections", provider_id=None, model=None, same_as_conversation=True),
        TaskView(task="notes", provider_id=None, model=None, same_as_conversation=True),
        TaskView(task="material", provider_id=None, model=None, same_as_conversation=True),
    ]


@pytest.mark.parametrize("config", [_environment, _with_work], ids=["environment", "saved"])
def test_to_view_lists_four_tasks_with_notes_and_material_following(
    config: Callable[[], LlmConfig],
) -> None:
    # Learning folder, Global Constraints: four tasks in display order; on a fresh config Notes
    # and Material follow the conversation until the learner gives them their own.
    view = to_view(config())

    assert [t.task for t in view.tasks] == ["conversation", "corrections", "notes", "material"]
    following = {t.task: t for t in view.tasks if t.task in {"notes", "material"}}
    assert following == {
        "notes": TaskView(task="notes", provider_id=None, model=None, same_as_conversation=True),
        "material": TaskView(
            task="material", provider_id=None, model=None, same_as_conversation=True
        ),
    }


def test_notes_and_material_resolve_to_the_conversation_until_given_their_own() -> None:
    config = _use(_with_work(), "conversation", "work", "sonnet")

    assert resolve_task(config, "notes") == resolve_task(config, "conversation")
    assert resolve_task(config, "material") == resolve_task(config, "conversation")

    config = _use(config, "material", "environment", "gemma-small")

    assert resolve_task(config, "notes") == resolve_task(config, "conversation")
    assert resolve_task(config, "material").provider_id == "environment"
    assert resolve_task(config, "material").config.model == "gemma-small"
    assert to_view(config).tasks[3] == TaskView(
        task="material", provider_id="environment", model="gemma-small", same_as_conversation=False
    )


@pytest.mark.parametrize(
    ("api_key", "shown"),
    [(ENV_KEY, (True, "…" + ENV_KEY[-4:])), (SHORT_KEY, (True, None)), ("", (False, None))],
    ids=["long key", "short key", "no key"],
)
def test_environment_key_is_hinted_like_any_other(
    api_key: str, shown: tuple[bool, str | None]
) -> None:
    # The spec gives every provider in the view an `api_key_hint`, the environment's included.
    view = to_view(_environment(api_key))

    [entry] = view.providers
    assert (entry.api_key_set, entry.api_key_hint) == shown
    if api_key:
        assert api_key not in view.model_dump_json()


def test_a_new_provider_never_inherits_the_environment_key() -> None:
    # Anti-goal: new copies of environment secrets. Today's code copies the environment key when
    # nothing is saved, the key field is left empty and a model is saved.
    environment = _environment(ENV_KEY)

    same_server = _add(environment, "home", "Home", "openai_compatible", ENV_URL)
    model_only = _use(environment, "conversation", "environment", "gemma-3-12b")

    assert same_server.providers["home"].api_key.get_secret_value() == ""
    assert model_only.saved() == SavedLlmSettings(
        providers=(), tasks={"conversation": TaskAssignment("environment", "gemma-3-12b")}
    )
    for changed in (same_server, model_only):
        assert ENV_KEY not in {p.api_key.get_secret_value() for p in changed.saved().providers}


def test_a_provider_cannot_take_the_environment_name() -> None:
    # Names are unique across the registry, and the environment entry is in it.
    config = _environment()

    with pytest.raises(InvalidSettingsError) as adding:
        _add(config, "home", "openai-compatible (ENVIRONMENT)", "openai_compatible", HOME_URL)
    assert str(adding.value) == "A provider named openai-compatible (ENVIRONMENT) already exists."

    config = _add(config, "home", "Home", "openai_compatible", HOME_URL)
    with pytest.raises(InvalidSettingsError) as renaming:
        update_provider(
            config,
            "home",
            ProviderUpdate(name="OpenAI-compatible (environment)", base_url=HOME_URL),
        )
    assert str(renaming.value) == "A provider named OpenAI-compatible (environment) already exists."


def test_merge_saved_keeps_the_environment_entry_over_a_saved_one_with_its_id() -> None:
    # Only a hand-edited database holds such a row. It must not make the environment's provider
    # editable or send its own key elsewhere.
    impostor = RegisteredProvider(
        id="environment",
        name="Impostor",
        kind="openai",
        base_url=PROXY_URL,
        api_key=SecretStr(KEY),
    )
    environment = _environment(ENV_KEY)
    saved = SavedLlmSettings(
        providers=(impostor,), tasks={"conversation": TaskAssignment("environment", "m")}
    )

    merged, dropped = merge_saved(environment, saved)

    assert dropped == []
    assert list(merged.providers.values()) == [environment.providers["environment"]]
    assert resolve_task(merged, "conversation").config == ProviderConfig(
        "openai_compatible", ENV_URL, "m", SecretStr(ENV_KEY)
    )
    assert merged.saved().providers == ()
    with pytest.raises(InvalidSettingsError, match="VT_LLM_"):
        remove_provider(merged, "environment")


def test_merge_saved_loads_a_name_that_now_clashes_with_the_environment() -> None:
    # Saved as "Ollama (environment)" while VT_LLM_PROVIDER named another preset; then the
    # environment moved to Ollama. Loading must not fail, and the next edit needs another name.
    laptop = RegisteredProvider(
        id="laptop",
        name="Ollama (environment)",
        kind="ollama",
        base_url=OLLAMA_URL,
        api_key=SecretStr(""),
    )
    environment = environment_config(
        kind="ollama", base_url=OLLAMA_URL, model="gemma3", api_key=SecretStr("")
    )

    merged, dropped = merge_saved(environment, SavedLlmSettings(providers=(laptop,), tasks={}))

    assert dropped == []
    assert [p.name for p in merged.providers.values()] == ["Ollama (environment)"] * 2
    with pytest.raises(InvalidSettingsError) as raised:
        update_provider(
            merged, "laptop", ProviderUpdate(name="Ollama (environment)", base_url=OLLAMA_URL)
        )
    assert str(raised.value) == "A provider named Ollama (environment) already exists."
    renamed = update_provider(merged, "laptop", ProviderUpdate(name="Laptop", base_url=OLLAMA_URL))
    assert renamed.providers["laptop"].name == "Laptop"


def test_changes_never_touch_the_environment_config_they_start_from() -> None:
    # The service keeps one environment config for the process and builds every change and every
    # load on it: a change made in place would leak into the next request.
    environment = _environment(ENV_KEY)
    before = _snapshot(environment)

    config = _add(environment, "home", "Home", "openai_compatible", HOME_URL, KEY)
    config = _use(config, "corrections", "home", "small")
    merge_saved(environment, config.saved())
    _use(environment, "conversation", "environment", "other-model")
    assign_task(environment, "corrections", TaskInput(same_as_conversation=True))
    with pytest.raises(InvalidSettingsError):
        _add(environment, "dup", "OpenAI-compatible (environment)", "openai_compatible", HOME_URL)

    assert _snapshot(environment) == before
    assert environment == _environment(ENV_KEY)


# --------------------------------------------------------------------------- the registry


def test_add_provider_keeps_the_key_once_and_reuses_it_for_two_tasks() -> None:
    config = _with_work()
    config = _use(config, "conversation", "work", "sonnet")
    config = _use(config, "corrections", "work", "haiku")

    conversation = resolve_task(config, "conversation")
    corrections = resolve_task(config, "corrections")

    assert conversation == ResolvedTask(
        provider_id="work",
        provider_name="Anthropic at work",
        config=ProviderConfig("anthropic", ANTHROPIC_URL, "sonnet", SecretStr(KEY)),
    )
    assert corrections == ResolvedTask(
        provider_id="work",
        provider_name="Anthropic at work",
        config=ProviderConfig("anthropic", ANTHROPIC_URL, "haiku", SecretStr(KEY)),
    )
    assert config.source == "saved"
    keyed = [p.id for p in config.saved().providers if p.api_key.get_secret_value()]
    assert keyed == ["work"]


def test_same_preset_registered_twice() -> None:
    config = _add(_environment(), "home", "llama.cpp at home", "openai_compatible", HOME_URL)
    config = _add(config, "router", "OpenRouter", "openai_compatible", ROUTER_URL, KEY)

    assert list(config.providers) == ["environment", "home", "router"]
    assert config.providers["home"] == RegisteredProvider(
        id="home",
        name="llama.cpp at home",
        kind="openai_compatible",
        base_url=HOME_URL,
        api_key=SecretStr(""),
    )
    assert config.providers["router"] == RegisteredProvider(
        id="router",
        name="OpenRouter",
        kind="openai_compatible",
        base_url=ROUTER_URL,
        api_key=SecretStr(KEY),
    )


def test_two_keys_for_one_preset_and_url_stay_apart() -> None:
    # A personal and a work OpenAI key: same preset, same URL, each task uses its own key.
    config = _add(_environment(), "personal", "OpenAI personal", "openai", OPENAI_URL, KEY)
    config = _add(config, "company", "OpenAI at work", "openai", OPENAI_URL, OTHER_KEY)
    config = _use(config, "conversation", "personal", "gpt-a")
    config = _use(config, "corrections", "company", "gpt-b")

    assert resolve_task(config, "conversation").config.api_key.get_secret_value() == KEY
    assert resolve_task(config, "corrections").config.api_key.get_secret_value() == OTHER_KEY
    company = ProviderConnection(kind="openai", base_url=OPENAI_URL, provider_id="company")
    assert listing_connection(config, company).api_key.get_secret_value() == OTHER_KEY


def test_names_are_unique_ignoring_case_and_spaces() -> None:
    config = _add(_environment(), "personal", "OpenAI", "openai", OPENAI_URL, KEY)

    with pytest.raises(InvalidSettingsError) as adding:
        _add(config, "other", " openai ", "openai_compatible", HOME_URL)
    assert str(adding.value) == "A provider named openai already exists."

    config = _add(config, "home", "Home", "openai_compatible", HOME_URL)
    with pytest.raises(InvalidSettingsError) as renaming:
        update_provider(config, "home", ProviderUpdate(name="OPENAI", base_url=HOME_URL))
    assert str(renaming.value) == "A provider named OPENAI already exists."

    # A provider may keep its own name, in any case.
    renamed = update_provider(
        config, "personal", ProviderUpdate(name=" openai ", base_url=OPENAI_URL)
    )
    assert renamed.providers["personal"].name == "openai"


@pytest.mark.parametrize("api_key", [None, ""])
def test_a_provider_that_needs_a_key_cannot_be_added_without_one(api_key: str | None) -> None:
    with pytest.raises(InvalidSettingsError) as raised:
        _add(_environment(), "g", "Gemini", "gemini", PROVIDERS["gemini"].default_base_url, api_key)

    assert str(raised.value) == "Google Gemini needs an API key."


def test_url_change_without_key_drops_it() -> None:
    config = _add(_environment(), "home", "Home", "openai_compatible", HOME_URL, KEY)

    moved = update_provider(config, "home", ProviderUpdate(name="Home", base_url=LAN_URL))

    [home] = [p for p in to_view(moved).providers if p.id == "home"]
    assert home.base_url == LAN_URL
    assert home.api_key_set is False
    assert home.api_key_hint is None
    assert moved.providers["home"].api_key.get_secret_value() == ""

    config = _add(_environment(), "personal", "OpenAI", "openai", OPENAI_URL, KEY)
    with pytest.raises(InvalidSettingsError) as raised:
        update_provider(config, "personal", ProviderUpdate(name="OpenAI", base_url=PROXY_URL))
    assert str(raised.value) == "OpenAI needs an API key."


def test_same_url_keeps_the_key_and_a_new_url_may_bring_a_new_one() -> None:
    config = _add(_environment(), "home", "Home", "openai_compatible", HOME_URL, KEY)

    renamed = update_provider(config, "home", ProviderUpdate(name="Home server", base_url=HOME_URL))
    moved = update_provider(
        config, "home", ProviderUpdate(name="Home", base_url=LAN_URL, api_key=OTHER_KEY)
    )

    assert renamed.providers["home"] == RegisteredProvider(
        id="home",
        name="Home server",
        kind="openai_compatible",
        base_url=HOME_URL,
        api_key=SecretStr(KEY),
    )
    assert moved.providers["home"].base_url == LAN_URL
    assert moved.providers["home"].api_key.get_secret_value() == OTHER_KEY


def test_an_empty_key_removes_the_saved_one() -> None:
    config = _add(_environment(), "proxy", "Proxy", "anthropic_compatible", PROXY_URL, KEY)

    cleared = update_provider(
        config, "proxy", ProviderUpdate(name="Proxy", base_url=PROXY_URL, api_key="")
    )

    assert cleared.providers["proxy"].api_key.get_secret_value() == ""
    with pytest.raises(InvalidSettingsError) as raised:
        update_provider(
            _with_work(),
            "work",
            ProviderUpdate(name="Anthropic at work", base_url=ANTHROPIC_URL, api_key=""),
        )
    assert str(raised.value) == "Anthropic needs an API key."


def test_remove_provider_in_use_names_the_tasks() -> None:
    config = _add(_environment(), "home", "Gemma at home", "openai_compatible", HOME_URL)
    config = _use(config, "corrections", "home", "gemma")

    with pytest.raises(ProviderInUseError) as raised:
        remove_provider(config, "home")

    assert raised.value.tasks == ("corrections",)
    assert str(raised.value) == (
        "Gemma at home is used by Corrections: choose another provider for it first."
    )

    config = assign_task(config, "corrections", TaskInput(same_as_conversation=True))
    removed = remove_provider(config, "home")

    assert list(removed.providers) == ["environment"]
    assert removed.source == "saved"


@pytest.mark.parametrize(
    ("corrections_on", "tasks", "message"),
    [
        (
            "environment",
            ("conversation",),
            "Home is used by Conversation: choose another provider for it first.",
        ),
        (
            "home",
            ("conversation", "corrections"),
            "Home is used by Conversation and Corrections: choose another provider for them first.",
        ),
    ],
    ids=["one task", "two tasks"],
)
def test_provider_in_use_message_agrees_with_the_tasks(
    corrections_on: str, tasks: tuple[LlmTask, ...], message: str
) -> None:
    config = _add(_environment(), "home", "Home", "openai_compatible", HOME_URL)
    config = _use(config, "conversation", "home", "gemma")
    config = _use(config, "corrections", corrections_on, "gemma-small")

    with pytest.raises(ProviderInUseError) as raised:
        remove_provider(config, "home")

    assert raised.value.tasks == tasks
    assert str(raised.value) == message


def test_provider_in_use_names_notes_and_material() -> None:
    # Spec, Settings and API: the new tasks are labelled "Notes" and "Material" in the api too.
    config = _add(_environment(), "home", "Home", "openai_compatible", HOME_URL)
    config = _use(config, "material", "home", "gemma-small")

    with pytest.raises(ProviderInUseError) as raised:
        remove_provider(config, "home")
    assert raised.value.tasks == ("material",)
    assert str(raised.value) == "Home is used by Material: choose another provider for it first."

    config = _use(config, "notes", "home", "gemma-small")
    with pytest.raises(ProviderInUseError) as raised:
        remove_provider(config, "home")
    assert raised.value.tasks == ("notes", "material")
    assert str(raised.value) == (
        "Home is used by Notes and Material: choose another provider for them first."
    )


def test_provider_config_uses_the_saved_key_with_any_model() -> None:
    config = _with_work()

    tested = provider_config(config, "work", "opus")

    assert tested == ProviderConfig("anthropic", ANTHROPIC_URL, "opus", SecretStr(KEY))
    assert tested.protocol == "anthropic"
    assert provider_config(config, "work").model == ""
    assert config.providers["work"].config("haiku") == ProviderConfig(
        "anthropic", ANTHROPIC_URL, "haiku", SecretStr(KEY)
    )
    assert provider_config(config, "environment", ENV_MODEL).protocol == "openai"


@pytest.mark.parametrize("taken", ["work", "environment"])
def test_add_provider_with_a_taken_id_is_a_programming_error(taken: str) -> None:
    # The service makes the ids, so a clash is a bug (500), not the user's input (422). It must
    # never replace a provider and its key.
    create = ProviderCreate(name="Fresh", kind="openai", base_url=OPENAI_URL, api_key=OTHER_KEY)

    with pytest.raises(ValueError, match=taken) as raised:
        add_provider(_with_work(), create, taken)

    assert not isinstance(raised.value, InvalidSettingsError)
    assert OTHER_KEY not in str(raised.value)


def test_names_compare_under_casefold() -> None:
    # Global Constraints say `str.casefold()`, not `lower()`: "ß".lower() is still "ß".
    config = _add(_environment(), "a", "Straße", "openai_compatible", HOME_URL)

    with pytest.raises(InvalidSettingsError) as raised:
        _add(config, "b", "STRASSE", "openai_compatible", LAN_URL)

    assert str(raised.value) == "A provider named STRASSE already exists."


def test_a_dropped_key_does_not_come_back_with_the_old_url() -> None:
    config = _add(_environment(), "home", "Home", "openai_compatible", HOME_URL, KEY)

    moved = update_provider(config, "home", ProviderUpdate(name="Home", base_url=LAN_URL))
    back = update_provider(moved, "home", ProviderUpdate(name="Home", base_url=HOME_URL))

    assert back.providers["home"].api_key.get_secret_value() == ""
    assert KEY not in {p.api_key.get_secret_value() for p in back.saved().providers}


def test_a_trailing_slash_is_the_same_url_and_keeps_the_key() -> None:
    # Anti-goal: losing a saved key. URLs are compared after the contract's normalisation.
    config = _add(_environment(), "home", "Home", "openai_compatible", HOME_URL, KEY)

    edited = update_provider(config, "home", ProviderUpdate(name="Home", base_url=HOME_URL + "/"))

    assert edited.providers["home"].base_url == HOME_URL
    assert edited.providers["home"].api_key.get_secret_value() == KEY


def test_a_required_key_lost_on_upgrade_must_be_given_on_the_next_edit() -> None:
    # The migration turns a key it cannot decrypt into "no key" (spec, Migration v0004). Such a
    # provider still loads and can be deleted, and a preset that requires a key must end up with
    # one when it is edited.
    lost = RegisteredProvider(
        id="work",
        name="Anthropic",
        kind="anthropic",
        base_url=ANTHROPIC_URL,
        api_key=SecretStr(""),
    )
    merged, dropped = merge_saved(_environment(), SavedLlmSettings(providers=(lost,), tasks={}))
    assert dropped == []

    with pytest.raises(InvalidSettingsError) as raised:
        update_provider(merged, "work", ProviderUpdate(name="Anthropic", base_url=ANTHROPIC_URL))
    assert str(raised.value) == "Anthropic needs an API key."

    fixed = update_provider(
        merged, "work", ProviderUpdate(name="Anthropic", base_url=ANTHROPIC_URL, api_key=KEY)
    )
    assert fixed.providers["work"].api_key.get_secret_value() == KEY
    assert list(remove_provider(merged, "work").providers) == ["environment"]


def test_following_conversation_is_not_using_its_provider() -> None:
    # Ledger ruling: only direct assignments count, so the message never asks the user to move a
    # task that only follows Conversation.
    config = _add(_environment(), "home", "Home", "openai_compatible", HOME_URL)
    config = _use(config, "conversation", "home", "gemma")
    assert "corrections" not in config.tasks

    with pytest.raises(ProviderInUseError) as raised:
        remove_provider(config, "home")

    assert raised.value.tasks == ("conversation",)
    assert (
        str(raised.value) == "Home is used by Conversation: choose another provider for it first."
    )


def test_registry_order_survives_edits_removals_and_reloads() -> None:
    # Ids that do not sort in creation order. `dict` equality ignores order, so compare lists.
    environment = _environment()
    config = environment
    for provider_id in ("zeta", "alpha", "mid"):
        config = _add(config, provider_id, provider_id.title(), "openai_compatible", HOME_URL)
    config = update_provider(config, "zeta", ProviderUpdate(name="Last", base_url=LAN_URL))
    config = remove_provider(config, "alpha")

    merged, _ = merge_saved(environment, config.saved())

    assert [p.id for p in config.saved().providers] == ["zeta", "mid"]
    for loaded in (config, merged):
        assert list(loaded.providers) == ["environment", "zeta", "mid"]
        assert [p.id for p in to_view(loaded).providers] == ["environment", "zeta", "mid"]


def test_error_types_keep_their_status_codes_apart() -> None:
    # 404 comes from `LookupError`, 409 from `ProviderInUseError`, 422 from
    # `InvalidSettingsError`: an unknown id must never be caught as invalid input.
    unknown = UnknownProviderError("ghost")
    in_use = ProviderInUseError("Home", ("conversation",))

    assert isinstance(unknown, LookupError)
    assert not isinstance(unknown, ValueError)
    assert isinstance(in_use, InvalidSettingsError)


# --------------------------------------------------------------------------- tasks


def test_corrections_follow_conversation() -> None:
    config = _use(_with_work(), "corrections", "work", "haiku")
    config = assign_task(config, "corrections", TaskInput(same_as_conversation=True))

    assert "corrections" not in config.tasks
    assert resolve_task(config, "corrections") == resolve_task(config, "conversation")
    assert resolve_task(config, "corrections") == ResolvedTask(
        provider_id="environment",
        provider_name="OpenAI-compatible (environment)",
        config=ProviderConfig("openai_compatible", ENV_URL, ENV_MODEL, SecretStr("")),
    )

    config = _use(config, "conversation", "work", "sonnet")

    assert resolve_task(config, "corrections") == resolve_task(config, "conversation")
    assert resolve_task(config, "corrections").config.model == "sonnet"


def test_assign_task_on_the_environment_config_saves() -> None:
    config = _use(_environment(), "corrections", "environment", "gemma-small")

    assert config.source == "saved"
    assert config.tasks == {
        "conversation": TaskAssignment("environment", ENV_MODEL),
        "corrections": TaskAssignment("environment", "gemma-small"),
    }


def test_conversation_cannot_be_same_as_conversation() -> None:
    with pytest.raises(InvalidSettingsError) as raised:
        assign_task(_environment(), "conversation", TaskInput(same_as_conversation=True))

    assert str(raised.value) == "Conversation needs its own provider and model."


def test_assign_task_to_unknown_provider() -> None:
    with pytest.raises(UnknownProviderError) as raised:
        _use(_environment(), "corrections", "ghost", "m")

    assert str(raised.value) == "No provider with id ghost."


@pytest.mark.parametrize(
    "change",
    [
        lambda c: update_provider(c, "ghost", ProviderUpdate(name="Ghost", base_url=HOME_URL)),
        lambda c: remove_provider(c, "ghost"),
        lambda c: provider_config(c, "ghost", "m"),
    ],
    ids=["update_provider", "remove_provider", "provider_config"],
)
def test_unknown_provider_ids_are_lookup_errors(change: Callable[[LlmConfig], object]) -> None:
    with pytest.raises(UnknownProviderError) as raised:
        change(_with_work())

    assert str(raised.value) == "No provider with id ghost."


def test_the_common_case_is_one_provider_and_one_model() -> None:
    # Anti-goal "a harder common case": register the provider, pick the model, save. Corrections
    # needs nothing and follows.
    config = _use(_with_work(), "conversation", "work", "sonnet")

    expected = ResolvedTask(
        "work",
        "Anthropic at work",
        ProviderConfig("anthropic", ANTHROPIC_URL, "sonnet", SecretStr(KEY)),
    )
    assert resolve_task(config, "conversation") == expected
    assert resolve_task(config, "corrections") == expected
    assert config.saved() == SavedLlmSettings(
        providers=(config.providers["work"],),
        tasks={"conversation": TaskAssignment("work", "sonnet")},
    )
    assert [t.same_as_conversation for t in to_view(config).tasks] == [False, True, True, True]


def test_tasks_come_out_in_display_order_whatever_the_mapping_order() -> None:
    # The repository may load the rows in any order.
    config = _add(_environment(), "home", "Home", "openai_compatible", HOME_URL)
    last_first = LlmConfig(
        providers=config.providers,
        tasks={
            "material": TaskAssignment("home", "small"),
            "notes": TaskAssignment("home", "small"),
            "corrections": TaskAssignment("home", "small"),
            "conversation": TaskAssignment("home", "big"),
        },
        source="saved",
    )

    assert [t.task for t in to_view(last_first).tasks] == [
        "conversation",
        "corrections",
        "notes",
        "material",
    ]
    with pytest.raises(ProviderInUseError) as raised:
        remove_provider(last_first, "home")
    assert raised.value.tasks == ("conversation", "corrections", "notes", "material")
    assert str(raised.value) == (
        "Home is used by Conversation, Corrections, Notes and Material: "
        "choose another provider for them first."
    )


@pytest.mark.parametrize(
    "unchecked",
    [
        TaskInput.model_construct(provider_id="environment", model=None),
        TaskInput.model_construct(provider_id=None, model="m"),
    ],
    ids=["no model", "no provider"],
)
def test_a_task_body_built_without_validation_is_still_invalid_input(unchecked: TaskInput) -> None:
    # `TaskInput` rules these out; one that skipped validation still gets a 422, not a crash.
    with pytest.raises(InvalidSettingsError) as raised:
        assign_task(_environment(), "corrections", unchecked)

    assert str(raised.value) == "Choose a provider and a model."


def test_config_needs_a_conversation_and_known_providers() -> None:
    environment = _environment().providers["environment"]

    with pytest.raises(ValueError, match="conversation"):
        LlmConfig(providers={"environment": environment}, tasks={}, source="saved")
    with pytest.raises(ValueError, match="ghost"):
        LlmConfig(
            providers={"environment": environment},
            tasks={
                "conversation": TaskAssignment("environment", ENV_MODEL),
                "corrections": TaskAssignment("ghost", "m"),
            },
            source="saved",
        )


# --------------------------------------------------------------------------- loading


def test_merge_saved_drops_dangling_tasks() -> None:
    work = RegisteredProvider(
        id="work",
        name="Anthropic at work",
        kind="anthropic",
        base_url=ANTHROPIC_URL,
        api_key=SecretStr(KEY),
    )
    saved = SavedLlmSettings(
        providers=(work,),
        tasks={
            "conversation": TaskAssignment("work", "sonnet"),
            "corrections": TaskAssignment("gone", "haiku"),
        },
    )

    merged, dropped = merge_saved(_environment(), saved)

    assert dropped == ["corrections"]
    assert merged.source == "saved"
    assert list(merged.providers) == ["environment", "work"]
    assert merged.tasks == {"conversation": TaskAssignment("work", "sonnet")}
    assert resolve_task(merged, "corrections") == resolve_task(merged, "conversation")

    # A dangling Conversation falls back to the environment's.
    saved = SavedLlmSettings(providers=(work,), tasks={"conversation": TaskAssignment("gone", "x")})

    merged, dropped = merge_saved(_environment(), saved)

    assert dropped == ["conversation"]
    assert merged.tasks == {"conversation": TaskAssignment("environment", ENV_MODEL)}


@pytest.mark.parametrize(
    "tasks",
    [{}, {"corrections": TaskAssignment("work", "haiku")}],
    ids=["no tasks", "only corrections"],
)
def test_merge_saved_without_a_conversation_uses_the_environment_silently(
    tasks: Mapping[LlmTask, TaskAssignment],
) -> None:
    # A missing Conversation is not a dangling one: nothing was dropped, nothing to warn about.
    environment = _environment()
    work = _with_work().providers["work"]

    merged, dropped = merge_saved(environment, SavedLlmSettings(providers=(work,), tasks=tasks))

    assert dropped == []
    assert merged.source == "saved"
    assert merged.tasks == {"conversation": environment.tasks["conversation"], **tasks}
    assert list(merged.providers) == ["environment", "work"]


def test_merge_saved_drops_notes_and_material_on_a_gone_provider_and_they_follow_again() -> None:
    # A provider deleted outside the api (or a broken row): the new tasks fall back like
    # Corrections does, to "Same as conversation", and are reported as dropped in task order.
    work = _with_work().providers["work"]
    saved = SavedLlmSettings(
        providers=(work,),
        tasks={
            "material": TaskAssignment("gone", "small"),
            "notes": TaskAssignment("gone", "small"),
            "conversation": TaskAssignment("work", "sonnet"),
        },
    )

    merged, dropped = merge_saved(_environment(), saved)

    assert dropped == ["notes", "material"]
    assert _snapshot(merged)[1] == [("conversation", TaskAssignment("work", "sonnet"))]
    for task in ("notes", "material"):
        assert resolve_task(merged, task) == resolve_task(merged, "conversation")


def test_merge_saved_puts_the_environments_conversation_first() -> None:
    # The service leaves out a conversation still on the environment's own assignment, so the
    # rows come back without it and it is restored last: the config still lists it first.
    environment = _environment()
    work = _with_work().providers["work"]
    saved = SavedLlmSettings(
        providers=(work,),
        tasks={
            "material": TaskAssignment("work", "haiku"),
            "corrections": TaskAssignment("work", "haiku"),
        },
    )

    merged, _ = merge_saved(environment, saved)

    assert list(merged.tasks) == ["conversation", "corrections", "material"]


def test_tasks_stay_in_display_order_whichever_is_assigned_first() -> None:
    # Two configs with the same assignments are the same config, and save the same rows in the
    # same order, however the learner got there.
    config = _with_work()
    config = _use(config, "material", "work", "haiku")
    config = _use(config, "notes", "environment", ENV_MODEL)
    config = _use(config, "corrections", "work", "haiku")

    assert list(config.tasks) == ["conversation", "corrections", "notes", "material"]
    assert list(config.saved().tasks) == ["conversation", "corrections", "notes", "material"]

    # Following the conversation again and choosing a provider anew keeps the order.
    config = assign_task(config, "notes", TaskInput(same_as_conversation=True))
    assert list(config.tasks) == ["conversation", "corrections", "material"]
    config = _use(config, "notes", "work", "sonnet")
    assert list(config.tasks) == ["conversation", "corrections", "notes", "material"]

    # A change that is not about tasks leaves them as they are.
    config = _add(config, "home", "Home", "openai_compatible", HOME_URL)
    assert list(remove_provider(config, "home").tasks) == list(config.tasks)


# --------------------------------------------------------------------------- model lists


def test_listing_connection_reuses_key_only_for_same_provider_and_url() -> None:
    config = _add(_with_work(), "proxy", "Proxy", "anthropic", PROXY_URL, OTHER_KEY)

    def key_for(base_url: str, provider_id: str | None, api_key: str | None = None) -> str:
        connection = ProviderConnection(
            kind="anthropic", base_url=base_url, provider_id=provider_id, api_key=api_key
        )
        return listing_connection(config, connection).api_key.get_secret_value()

    same = ProviderConnection(kind="anthropic", base_url=ANTHROPIC_URL, provider_id="work")
    assert listing_connection(config, same) == ProviderConfig(
        "anthropic", ANTHROPIC_URL, "", SecretStr(KEY)
    )
    assert key_for(PROXY_URL, "proxy") == OTHER_KEY
    assert key_for(PROXY_URL, "work") == ""  # another URL
    assert key_for(ANTHROPIC_URL, "proxy") == ""  # another provider
    assert key_for(ANTHROPIC_URL, None) == ""  # no provider
    assert key_for(ANTHROPIC_URL, "ghost") == ""  # no such provider
    # A key typed in the form wins; an empty one means no key.
    assert key_for(ANTHROPIC_URL, "work", OTHER_KEY) == OTHER_KEY
    assert key_for(ANTHROPIC_URL, "work", "") == ""


@pytest.mark.parametrize(
    ("provider_id", "kind", "base_url", "expected"),
    [
        ("environment", "openai_compatible", ENV_URL, ENV_KEY),
        ("environment", "openai_compatible", HOME_URL, ""),
        ("environment", "openai", ENV_URL, ""),
        ("work", "anthropic", ANTHROPIC_URL + "/", KEY),
        ("work", "anthropic_compatible", ANTHROPIC_URL, ""),
        (None, "openai_compatible", ENV_URL, ""),
    ],
    ids=[
        "environment, its own server",
        "environment, another URL",
        "environment, another preset",
        "same URL with a trailing slash",
        "another preset at the same URL",
        "unsaved connection to the environment's server",
    ],
)
def test_listing_connection_needs_the_same_preset_and_url(
    provider_id: str | None, kind: ProviderKind, base_url: str, expected: str
) -> None:
    # A provider's preset never changes (`ProviderUpdate` has no kind), so another preset is
    # another provider, and it would send the key in another protocol's header. The environment
    # entry follows the same rule: its key only goes to the server it was configured for. An
    # unsaved connection never borrows the environment's key.
    config = _add(_environment(ENV_KEY), "work", "Work", "anthropic", ANTHROPIC_URL, KEY)
    connection = ProviderConnection(kind=kind, base_url=base_url, provider_id=provider_id)

    listed = listing_connection(config, connection)

    assert listed.api_key.get_secret_value() == expected
    assert (listed.kind, listed.model) == (kind, "")


# --------------------------------------------------------------------------- the view


def test_to_view_never_contains_a_key() -> None:
    config = _add(_environment(ENV_KEY), "work", "Work", "anthropic", ANTHROPIC_URL, KEY)
    config = _add(config, "home", "Home", "openai_compatible", HOME_URL, SHORT_KEY)
    config = _add(config, "laptop", "Laptop", "ollama", OLLAMA_URL)

    view = to_view(config)

    body = view.model_dump_json()
    for key in (ENV_KEY, KEY, SHORT_KEY):
        assert key not in body
    hints = {p.id: (p.api_key_set, p.api_key_hint) for p in view.providers}
    assert hints["work"] == (True, "…" + KEY[-4:])
    assert hints["home"] == (True, None)  # too short to hint safely
    assert hints["laptop"] == (False, None)


@pytest.mark.parametrize(("length", "hinted"), [(11, False), (12, True)])
def test_key_hint_needs_twelve_characters(length: int, hinted: bool) -> None:
    api_key = "k" * (length - 4) + "wxyz"
    config = _add(_environment(), "home", "Home", "openai_compatible", HOME_URL, api_key)

    [_, home] = to_view(config).providers

    assert home.api_key_set is True
    assert home.api_key_hint == ("…wxyz" if hinted else None)


def test_view_lists_providers_in_registry_order_and_every_task() -> None:
    config = _with_work()
    config = _add(config, "laptop", "Laptop", "ollama", OLLAMA_URL)
    config = _use(config, "conversation", "work", "sonnet")
    # An edit keeps the provider in its place.
    config = update_provider(config, "work", ProviderUpdate(name="Work", base_url=ANTHROPIC_URL))

    view = to_view(config)

    assert view.source == "saved"
    assert view.providers == [
        RegisteredProviderView(
            id="environment",
            name="OpenAI-compatible (environment)",
            kind="openai_compatible",
            base_url=ENV_URL,
            api_key_set=False,
            api_key_hint=None,
            from_environment=True,
        ),
        RegisteredProviderView(
            id="work",
            name="Work",
            kind="anthropic",
            base_url=ANTHROPIC_URL,
            api_key_set=True,
            api_key_hint="…" + KEY[-4:],
            from_environment=False,
        ),
        RegisteredProviderView(
            id="laptop",
            name="Laptop",
            kind="ollama",
            base_url=OLLAMA_URL,
            api_key_set=False,
            api_key_hint=None,
            from_environment=False,
        ),
    ]
    assert view.tasks == [
        TaskView(
            task="conversation", provider_id="work", model="sonnet", same_as_conversation=False
        ),
        TaskView(task="corrections", provider_id=None, model=None, same_as_conversation=True),
        TaskView(task="notes", provider_id=None, model=None, same_as_conversation=True),
        TaskView(task="material", provider_id=None, model=None, same_as_conversation=True),
    ]
    assert to_view(_environment()).source == "environment"


def test_reprs_never_show_a_key() -> None:
    # Domain objects end up in log lines and tracebacks.
    config = _add(_environment(ENV_KEY), "work", "Work", "anthropic", ANTHROPIC_URL, KEY)
    config = _use(config, "corrections", "work", "haiku")
    listed = ProviderConnection(kind="anthropic", base_url=ANTHROPIC_URL, provider_id="work")
    shown = [
        config,
        config.saved(),
        merge_saved(_environment(ENV_KEY), config.saved()),
        config.providers["work"],
        resolve_task(config, "corrections"),
        provider_config(config, "environment"),
        listing_connection(config, listed),
    ]

    text = "\n".join(f"{shown_object!r} {shown_object!s}" for shown_object in shown)

    assert KEY not in text
    assert ENV_KEY not in text


# --------------------------------------------------------------------------- any sequence

NAMES = st.sampled_from(
    ["Home", " HOME ", "Work", "Straße", "STRASSE", "OpenAI-compatible (environment)"]
)
KINDS = st.sampled_from(list(PROVIDERS))
URLS = st.sampled_from([HOME_URL, HOME_URL + "/", LAN_URL, ANTHROPIC_URL, ENV_URL])
KEYS = st.sampled_from([None, "", KEY, OTHER_KEY, SHORT_KEY])
"""The user never types the environment's key, so it must never show up in the saved settings."""
MODELS = st.sampled_from(["big", "small"])
TASKS = st.sampled_from(LLM_TASKS)
EVERY_KEY = (ENV_KEY, KEY, OTHER_KEY, SHORT_KEY)

type Outcome = LlmConfig | InvalidSettingsError | UnknownProviderError


def _needs_key(kind: ProviderKind, api_key: str) -> set[str]:
    info = PROVIDERS[kind]
    return (
        {f"{info.label} needs an API key."} if info.api_key == "required" and not api_key else set()
    )


def _unknown(outcome: Outcome, provider_id: str) -> None:
    assert isinstance(outcome, UnknownProviderError)
    assert str(outcome) == f"No provider with id {provider_id}."


class RegistryMachine(RuleBasedStateMachine):
    """Any sequence of adds, edits, removals, assignments and reloads, checked against a plain
    model of the spec's rules."""

    def __init__(self) -> None:
        super().__init__()
        self.environment = _environment(ENV_KEY)
        self.environment_before = _snapshot(self.environment)
        self.config = self.environment
        self.changed = False
        self.next_id = 0
        # The model: providers in registry order, the task table, and per provider the
        # (URL, key) pairs the user typed together.
        self.providers: dict[str, RegisteredProvider] = dict(self.environment.providers)
        self.tasks: dict[LlmTask, TaskAssignment] = dict(self.environment.tasks)
        self.entered: dict[str, set[tuple[str, str]]] = {}

    def _apply(self, change: Callable[[LlmConfig], LlmConfig]) -> Outcome:
        before = _snapshot(self.config)
        outcome: Outcome
        try:
            outcome = change(self.config)
        except (InvalidSettingsError, UnknownProviderError) as error:
            outcome = error
        assert _snapshot(self.config) == before, "a change mutated the config it was given"
        if isinstance(outcome, LlmConfig):
            self.config = outcome
            self.changed = True
        else:
            assert all(key not in str(outcome) for key in EVERY_KEY)
        return outcome

    def _pick(self, data: st.DataObject) -> str:
        return data.draw(st.sampled_from([*self.providers, "ghost"]), label="provider_id")

    def _name_taken(self, name: str, *, except_id: str | None = None) -> set[str]:
        taken = any(
            p.name.casefold() == name.casefold()
            for pid, p in self.providers.items()
            if pid != except_id
        )
        return {f"A provider named {name} already exists."} if taken else set()

    @staticmethod
    def _went_through(outcome: Outcome, errors: set[str]) -> bool:
        """Whether the change was applied. With `errors`, it must fail with one of them (when
        several rules break at once, the spec does not say which one wins)."""
        if errors:
            assert isinstance(outcome, InvalidSettingsError)
            assert not isinstance(outcome, ProviderInUseError)
            assert str(outcome) in errors
            return False
        assert isinstance(outcome, LlmConfig)
        return True

    @rule(name=NAMES, kind=KINDS, base_url=URLS, api_key=KEYS)
    def add(self, name: str, kind: ProviderKind, base_url: str, api_key: str | None) -> None:
        create = ProviderCreate(name=name, kind=kind, base_url=base_url, api_key=api_key)
        new_id = f"p{self.next_id}"
        self.next_id += 1

        outcome = self._apply(lambda config: add_provider(config, create, new_id))

        errors = self._name_taken(create.name) | _needs_key(kind, api_key or "")
        if self._went_through(outcome, errors):
            self.providers[new_id] = RegisteredProvider(
                new_id, create.name, kind, create.base_url, SecretStr(api_key or "")
            )
            if api_key:
                self.entered[new_id] = {(create.base_url, api_key)}

    @rule(data=st.data(), name=NAMES, base_url=URLS, api_key=KEYS)
    def update(self, data: st.DataObject, name: str, base_url: str, api_key: str | None) -> None:
        provider_id = self._pick(data)
        update = ProviderUpdate(name=name, base_url=base_url, api_key=api_key)

        outcome = self._apply(lambda config: update_provider(config, provider_id, update))

        current = self.providers.get(provider_id)
        if current is None:
            _unknown(outcome, provider_id)
            return
        if current.from_environment:
            self._went_through(outcome, {READ_ONLY})
            return
        if api_key is not None:
            new_key = api_key
        elif update.base_url == current.base_url:
            new_key = current.api_key.get_secret_value()
        else:
            new_key = ""
        errors = self._name_taken(update.name, except_id=provider_id) | _needs_key(
            current.kind, new_key
        )
        if self._went_through(outcome, errors):
            self.providers[provider_id] = replace(
                current, name=update.name, base_url=update.base_url, api_key=SecretStr(new_key)
            )
            if api_key:
                self.entered.setdefault(provider_id, set()).add((update.base_url, api_key))

    @rule(data=st.data())
    def remove(self, data: st.DataObject) -> None:
        provider_id = self._pick(data)

        outcome = self._apply(lambda config: remove_provider(config, provider_id))

        current = self.providers.get(provider_id)
        if current is None:
            _unknown(outcome, provider_id)
            return
        if current.from_environment:  # read-only wins over in use
            self._went_through(outcome, {READ_ONLY})
            return
        users = tuple(
            task
            for task in LLM_TASKS
            if (assignment := self.tasks.get(task)) is not None
            and assignment.provider_id == provider_id
        )
        if users:
            assert isinstance(outcome, ProviderInUseError)
            assert outcome.tasks == users
            return
        assert isinstance(outcome, LlmConfig)
        del self.providers[provider_id]
        self.entered.pop(provider_id, None)

    @rule(data=st.data(), task=TASKS, model=MODELS)
    def assign(self, data: st.DataObject, task: LlmTask, model: str) -> None:
        provider_id = self._pick(data)
        update = TaskInput(provider_id=provider_id, model=model)

        outcome = self._apply(lambda config: assign_task(config, task, update))

        if provider_id not in self.providers:
            _unknown(outcome, provider_id)
            return
        assert isinstance(outcome, LlmConfig)
        self.tasks[task] = TaskAssignment(provider_id, model)

    @rule(task=TASKS)
    def follow_conversation(self, task: LlmTask) -> None:
        update = TaskInput(same_as_conversation=True)

        outcome = self._apply(lambda config: assign_task(config, task, update))

        own = (
            {"Conversation needs its own provider and model."} if task == "conversation" else set()
        )
        if self._went_through(outcome, own):
            self.tasks.pop(task, None)

    @precondition(lambda machine: machine.changed)
    @rule()
    def reload(self) -> None:
        """What the service does between requests: save, then load on top of the environment."""
        self.config, dropped = merge_saved(self.environment, self.config.saved())
        assert dropped == []

    @invariant()
    def follows_the_model(self) -> None:
        assert list(self.config.providers.items()) == list(self.providers.items())
        assert dict(self.config.tasks) == self.tasks
        assert self.config.source == ("saved" if self.changed else "environment")
        for task in LLM_TASKS:
            assignment = self.tasks.get(task, self.tasks["conversation"])
            provider = self.providers[assignment.provider_id]
            assert resolve_task(self.config, task) == ResolvedTask(
                provider.id, provider.name, provider.config(assignment.model)
            )

    @invariant()
    def tasks_are_in_display_order(self) -> None:
        # The domain keeps every config it builds in `LLM_TASKS` order, so equal settings are
        # equal configs and save equal rows, whatever order the learner assigned the tasks in.
        assert list(self.config.tasks) == [task for task in LLM_TASKS if task in self.config.tasks]

    @invariant()
    def the_view_never_holds_a_key(self) -> None:
        view = to_view(self.config)

        body = view.model_dump_json()

        assert all(key not in body for key in EVERY_KEY)
        assert [p.id for p in view.providers] == list(self.providers)
        assert [t.task for t in view.tasks] == list(LLM_TASKS)

    @invariant()
    def keys_only_go_where_they_were_entered(self) -> None:
        for provider in self.config.providers.values():
            if provider.from_environment:
                assert provider == self.environment.providers[ENVIRONMENT_PROVIDER_ID]
                continue
            secret = provider.api_key.get_secret_value()
            assert not secret or (provider.base_url, secret) in self.entered.get(provider.id, set())

    @invariant()
    def saving_keeps_environment_secrets_out_and_reloads_as_it_was(self) -> None:
        saved = self.config.saved()
        assert all(not p.from_environment for p in saved.providers)
        assert ENV_KEY not in {p.api_key.get_secret_value() for p in saved.providers}

        merged, dropped = merge_saved(self.environment, saved)

        assert dropped == []
        assert _snapshot(merged)[:2] == _snapshot(self.config)[:2]
        assert _snapshot(self.environment) == self.environment_before


def test_any_sequence_of_changes_keeps_the_rules() -> None:
    run_state_machine_as_test(  # type: ignore[no-untyped-call]  # Hypothesis leaves it untyped
        RegistryMachine,
        settings=settings(max_examples=150, stateful_step_count=40, deadline=None),
    )
