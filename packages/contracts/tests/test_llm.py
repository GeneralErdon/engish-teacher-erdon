import importlib
import json
import pkgutil
import re
from collections.abc import Callable, Iterator
from typing import Any, get_args
from uuid import uuid4

import pytest
from pydantic import BaseModel, ValidationError
from pydantic.json_schema import JsonSchemaMode

import vt_contracts
from vt_contracts.llm import (
    ENVIRONMENT_PROVIDER_ID,
    LLM_TASKS,
    LlmSettingsView,
    LlmTask,
    ProviderConnection,
    ProviderCreate,
    ProviderInUse,
    ProviderUpdate,
    RegisteredProviderView,
    TaskInput,
    TaskTestRequest,
    TaskView,
)

KEY = "fake" * 3 + "3456"  # built, not a literal: secret scanners flag key-like literals
URL = "https://api.openai.com/v1"


def _create(name: str = "Home", api_key: str | None = None) -> ProviderCreate:
    return ProviderCreate(name=name, kind="openai", base_url=URL, api_key=api_key)


def _update(name: str = "Home", api_key: str | None = None) -> ProviderUpdate:
    return ProviderUpdate(name=name, base_url=URL, api_key=api_key)


# ---------------------------------------------------------------- tasks


def test_llm_tasks_order() -> None:
    # Global Constraints: the display order, Notes and Material after the two of project 1.
    assert LLM_TASKS == ("conversation", "corrections", "notes", "material")
    # One list of tasks, not two that can drift apart when project 2 adds more.
    assert get_args(LlmTask.__value__) == LLM_TASKS


@pytest.mark.parametrize("task", ["notes", "material"])
def test_the_new_tasks_travel_in_every_task_field(task: str) -> None:
    view = TaskView.model_validate(
        {"task": task, "provider_id": None, "model": None, "same_as_conversation": True}
    )
    in_use = ProviderInUse.model_validate({"detail": "x", "tasks": [task]})

    assert (view.task, in_use.tasks) == (task, [task])


def test_environment_provider_id() -> None:
    assert ENVIRONMENT_PROVIDER_ID == "environment"


def test_task_input_is_one_form_or_the_other() -> None:
    same = TaskInput(same_as_conversation=True)
    own = TaskInput(provider_id="abc", model="m")

    assert (same.provider_id, same.model, same.same_as_conversation) == (None, None, True)
    assert (own.provider_id, own.model, own.same_as_conversation) == ("abc", "m", False)

    with pytest.raises(ValidationError):
        TaskInput()
    with pytest.raises(ValidationError):
        TaskInput(provider_id="abc")
    with pytest.raises(ValidationError):
        TaskInput(same_as_conversation=True, model="m")
    with pytest.raises(ValidationError):
        TaskInput(provider_id="abc", model="has space")


def test_task_input_accepts_explicit_nulls_for_same_as_conversation() -> None:
    task = TaskInput.model_validate_json(
        '{"provider_id": null, "model": null, "same_as_conversation": true}'
    )

    assert task == TaskInput(same_as_conversation=True)


@pytest.mark.parametrize(
    "fields",
    [
        {"model": "m"},
        {"same_as_conversation": True, "provider_id": "abc"},
        {"same_as_conversation": True, "provider_id": "abc", "model": "m"},
    ],
)
def test_task_input_never_mixes_the_two_forms(fields: dict[str, object]) -> None:
    with pytest.raises(ValidationError):
        TaskInput.model_validate(fields)


@pytest.mark.parametrize(
    "fields", [{"provider_id": "abc"}, {"model": "m"}, {}], ids=["no model", "no provider", "none"]
)
def test_test_request_needs_a_provider_and_a_model(fields: dict[str, object]) -> None:
    assert TaskTestRequest(provider_id="abc", model="m").model_dump() == {
        "provider_id": "abc",
        "model": "m",
    }
    with pytest.raises(ValidationError):
        TaskTestRequest.model_validate(fields)


MODEL_FIELDS: dict[str, Callable[[str], str | None]] = {
    "TaskTestRequest": lambda model: TaskTestRequest(provider_id="abc", model=model).model,
    "TaskInput": lambda model: TaskInput(provider_id="abc", model=model).model,
}


@pytest.mark.parametrize("read_back", MODEL_FIELDS.values(), ids=MODEL_FIELDS.keys())
@pytest.mark.parametrize("model", ["", "has spaces", "x" * 201])
def test_model_name_is_one_non_empty_token(
    read_back: Callable[[str], str | None], model: str
) -> None:
    assert read_back("x" * 200) == "x" * 200
    with pytest.raises(ValidationError):
        read_back(model)


def test_provider_in_use_names_the_tasks() -> None:
    body = ProviderInUse(detail="Home is used by Corrections.", tasks=["corrections"])

    assert body.model_dump() == {"detail": "Home is used by Corrections.", "tasks": ["corrections"]}
    with pytest.raises(ValidationError):
        ProviderInUse.model_validate({"detail": "x", "tasks": ["not-a-task"]})


# ---------------------------------------------------------------- provider ids


PROVIDER_ID_FIELDS: dict[str, Callable[[str], str | None]] = {
    "TaskTestRequest": lambda pid: TaskTestRequest(provider_id=pid, model="m").provider_id,
    "TaskInput": lambda pid: TaskInput(provider_id=pid, model="m").provider_id,
    "ProviderConnection": lambda pid: (
        ProviderConnection(kind="openai", base_url=URL, provider_id=pid).provider_id
    ),
}


@pytest.mark.parametrize("read_back", PROVIDER_ID_FIELDS.values(), ids=PROVIDER_ID_FIELDS.keys())
@pytest.mark.parametrize(
    "provider_id", [ENVIRONMENT_PROVIDER_ID, uuid4().hex, "a", "x" * 40, "Home_llama-2"]
)
def test_provider_id_accepts_short_url_safe_tokens(
    read_back: Callable[[str], str | None], provider_id: str
) -> None:
    assert read_back(provider_id) == provider_id


@pytest.mark.parametrize("read_back", PROVIDER_ID_FIELDS.values(), ids=PROVIDER_ID_FIELDS.keys())
@pytest.mark.parametrize("provider_id", ["", "x" * 41, "has space", "../etc", "abc\n", "café"])
def test_provider_id_rejects_anything_else(
    read_back: Callable[[str], str | None], provider_id: str
) -> None:
    with pytest.raises(ValidationError):
        read_back(provider_id)


# ---------------------------------------------------------------- providers


def test_provider_name_is_trimmed_and_bounded() -> None:
    assert _create(name="  Home  ").name == "Home"
    assert _create(name="  " + "x" * 60 + "  ").name == "x" * 60  # the bound counts after trimming

    for name in ("", "   ", "x" * 61):
        with pytest.raises(ValidationError):
            _create(name=name)


def test_provider_update_has_the_create_rules_but_no_kind() -> None:
    assert _update(name="  Home  ").name == "Home"
    for name in ("", "   ", "x" * 61):
        with pytest.raises(ValidationError):
            _update(name=name)

    with pytest.raises(ValidationError):
        ProviderUpdate.model_validate({"name": "Home", "base_url": URL, "kind": "openai"})


@pytest.mark.parametrize(
    "fields",
    [
        {"base_url": URL},
        {"name": "Home"},
        {"name": None, "base_url": URL},
        {"name": "Home", "base_url": None},
    ],
    ids=["no name", "no url", "null name", "null url"],
)
def test_provider_update_is_the_whole_provider_not_a_patch(fields: dict[str, object]) -> None:
    # `PUT` sends the provider again: a missing or null name or URL is an error, never "keep it".
    # Only the key has a "keep" value (`None`), because the api never sends the key back.
    with pytest.raises(ValidationError):
        ProviderUpdate.model_validate(fields)


STORED_URL: dict[str, Callable[[str], str]] = {
    "ProviderConnection": lambda url: ProviderConnection(kind="ollama", base_url=url).base_url,
    "ProviderCreate": lambda url: ProviderCreate(name="Home", kind="ollama", base_url=url).base_url,
    "ProviderUpdate": lambda url: ProviderUpdate(name="Home", base_url=url).base_url,
}


@pytest.mark.parametrize("read_back", STORED_URL.values(), ids=STORED_URL.keys())
@pytest.mark.parametrize(
    ("given", "stored"),
    [
        ("https://api.openai.com/v1/", "https://api.openai.com/v1"),
        ("http://localhost:11434", "http://localhost:11434"),
        ("https://ollama.com/", "https://ollama.com"),
    ],
)
def test_base_url_is_stored_without_a_trailing_slash(
    read_back: Callable[[str], str], given: str, stored: str
) -> None:
    assert read_back(given) == stored


@pytest.mark.parametrize("read_back", STORED_URL.values(), ids=STORED_URL.keys())
@pytest.mark.parametrize("url", ["", "ftp://example.com", "not a url", "localhost:11434"])
def test_base_url_must_be_http(read_back: Callable[[str], str], url: str) -> None:
    with pytest.raises(ValidationError):
        read_back(url)


STORED_KEY: dict[str, Callable[[str | None], str | None]] = {
    "ProviderCreate": lambda key: _create(api_key=key).api_key,
    "ProviderUpdate": lambda key: _update(api_key=key).api_key,
    "ProviderConnection": lambda key: (
        ProviderConnection(kind="openai", base_url=URL, api_key=key).api_key
    ),
}


@pytest.mark.parametrize("read_back", STORED_KEY.values(), ids=STORED_KEY.keys())
def test_api_key_is_bounded(read_back: Callable[[str | None], str | None]) -> None:
    assert read_back("k" * 500) == "k" * 500
    with pytest.raises(ValidationError):
        read_back("k" * 501)


@pytest.mark.parametrize("read_back", STORED_KEY.values(), ids=STORED_KEY.keys())
@pytest.mark.parametrize("key", [None, "", KEY], ids=["keep", "remove", "replace"])
def test_api_key_keeps_removes_or_replaces(
    read_back: Callable[[str | None], str | None], key: str | None
) -> None:
    assert read_back(key) == key


def test_api_key_and_provider_default_to_reusing_the_saved_ones() -> None:
    connection = ProviderConnection(kind="anthropic", base_url="https://api.anthropic.com")

    assert (connection.api_key, connection.provider_id) == (None, None)
    assert ProviderCreate(name="Home", kind="ollama", base_url=URL).api_key is None
    assert ProviderUpdate(name="Home", base_url=URL).api_key is None


@pytest.mark.parametrize("read_back", STORED_KEY.values(), ids=STORED_KEY.keys())
@pytest.mark.parametrize(
    "given",
    [" " + KEY, KEY + "\n", "  " + KEY + "\n", "\t" + KEY + "\r\n", KEY + " \u00a0"],
    ids=["leading space", "trailing newline", "both", "tab and crlf", "trailing nbsp"],
)
def test_api_key_surrounding_whitespace_is_stripped(
    read_back: Callable[[str | None], str | None], given: str
) -> None:
    # A pasted key often ends in a newline. Sent as is, it breaks the header, and h11's error
    # message quotes the whole header value: the key would end up in a log line.
    assert read_back(given) == KEY


@pytest.mark.parametrize("read_back", STORED_KEY.values(), ids=STORED_KEY.keys())
@pytest.mark.parametrize(
    "inner",
    [" ", "\t", "\n", "\r", "\x00", "\x1b", "\x7f", "\u00a0"],
    ids=["space", "tab", "newline", "cr", "nul", "escape", "del", "nbsp"],
)
def test_api_key_rejects_whitespace_or_control_characters_inside(
    read_back: Callable[[str | None], str | None], inner: str
) -> None:
    key = KEY[:8] + inner + KEY[8:]

    with pytest.raises(ValidationError) as caught:
        read_back(key)

    (error,) = caught.value.errors()
    assert error["loc"] == ("api_key",)
    assert KEY[8:] not in error["msg"]  # the message names the problem, not the key


@pytest.mark.parametrize("read_back", STORED_KEY.values(), ids=STORED_KEY.keys())
@pytest.mark.parametrize(
    "blank",
    [" ", "   ", "\t", "\n", " \r\n\t "],
    ids=["space", "spaces", "tab", "newline", "mixed"],
)
def test_api_key_of_only_whitespace_means_no_key(
    read_back: Callable[[str | None], str | None], blank: str
) -> None:
    # `""`: the same meaning as an empty field ("remove the key", "send none"), never "keep".
    assert read_back(blank) == ""


@pytest.mark.parametrize(
    "build",
    [
        lambda key: _create(api_key=key),
        lambda key: _update(api_key=key),
        lambda key: ProviderConnection(kind="openai", base_url=URL, api_key=key),
    ],
    ids=STORED_KEY.keys(),
)
@pytest.mark.parametrize(
    "key",
    [KEY + "k" * (501 - len(KEY)), KEY[:8] + " " + KEY[8:]],
    ids=["too long", "space inside"],
)
def test_a_rejected_key_is_not_in_the_error_message(
    build: Callable[[str], BaseModel], key: str
) -> None:
    # Pydantic quotes the input in `str(ValidationError)` unless told not to. That text ends up in
    # tracebacks, log lines and test reports, all of which must never hold a key.
    with pytest.raises(ValidationError) as caught:
        build(key)

    assert KEY[8:] not in str(caught.value)
    assert KEY[8:] not in repr(caught.value)


def test_rejects_unknown_fields_and_kinds() -> None:
    with pytest.raises(ValidationError):
        ProviderConnection.model_validate({"kind": "openai", "base_url": URL, "extra": 1})
    with pytest.raises(ValidationError):
        ProviderConnection.model_validate({"kind": "mistral", "base_url": URL})
    with pytest.raises(ValidationError):
        ProviderCreate.model_validate({"name": "Home", "kind": "mistral", "base_url": URL})


# ---------------------------------------------------------------- views


def test_settings_view_round_trips_through_json() -> None:
    work = uuid4().hex
    view = LlmSettingsView(
        source="saved",
        providers=[
            RegisteredProviderView(
                id=ENVIRONMENT_PROVIDER_ID,
                name="OpenAI-compatible (environment)",
                kind="openai_compatible",
                base_url="http://llm:8080/v1",
                api_key_set=False,
                api_key_hint=None,
                from_environment=True,
            ),
            RegisteredProviderView(
                id=work,
                name="Anthropic at work",
                kind="anthropic",
                base_url="https://api.anthropic.com",
                api_key_set=True,
                api_key_hint="…" + KEY[-4:],
                from_environment=False,
            ),
        ],
        tasks=[
            TaskView(
                task="conversation", provider_id=work, model="sonnet", same_as_conversation=False
            ),
            TaskView(task="corrections", provider_id=None, model=None, same_as_conversation=True),
        ],
    )

    assert LlmSettingsView.model_validate_json(view.model_dump_json()) == view


def test_settings_view_has_no_field_for_a_key() -> None:
    schema = json.dumps(LlmSettingsView.model_json_schema())

    assert '"api_key"' not in schema
    assert '"api_key_set"' in schema  # the check above looks at the right schema


@pytest.mark.parametrize("model", ["", "gemma 3 4b"], ids=["empty", "with spaces"])
def test_views_show_what_the_server_holds_without_checking_it(model: str) -> None:
    # Server output, so plain `str` with no rules of its own. `VT_LLM_MODEL` can be any string:
    # a model the input types refuse must still reach the settings page, where the user can
    # point Conversation at another provider, instead of turning `GET /v1/llm/settings` into a 500.
    view = TaskView(
        task="conversation",
        provider_id=ENVIRONMENT_PROVIDER_ID,
        model=model,
        same_as_conversation=False,
    )

    assert view.model == model
    with pytest.raises(ValidationError):
        TaskInput(provider_id=ENVIRONMENT_PROVIDER_ID, model=model)  # the same model, as input


# ---------------------------------------------------------------- keys never go out

_KEY_LIKE = re.compile(r"key|secret|token|passw|credential", re.IGNORECASE)


def _contract_models() -> Iterator[type[BaseModel]]:
    for info in pkgutil.iter_modules(vt_contracts.__path__):
        module = importlib.import_module(f"vt_contracts.{info.name}")
        for value in vars(module).values():
            if (
                isinstance(value, type)
                and issubclass(value, BaseModel)
                and value.__module__ == module.__name__
                and not value.__name__.startswith("_")
            ):
                yield value


def _holds_text(schema: dict[str, Any], defs: dict[str, Any]) -> bool:
    if "$ref" in schema:
        return _holds_text(defs[str(schema["$ref"]).rsplit("/", 1)[-1]], defs)
    if "anyOf" in schema:
        return any(_holds_text(branch, defs) for branch in schema["anyOf"])
    if schema.get("type") == "array":
        return _holds_text(schema["items"], defs)
    return schema.get("type") == "string" and "enum" not in schema and "const" not in schema


def test_keys_travel_only_in_the_three_request_bodies() -> None:
    # Every free-text field named like a key, a secret, a token or a password, in every contract:
    # REST bodies and WebSocket events. A new one fails here until someone rules it carries no key.
    found: set[str] = set()
    for model in _contract_models():
        schema = model.model_json_schema(mode="serialization")
        for name, field in schema.get("properties", {}).items():
            if _KEY_LIKE.search(name) and _holds_text(field, schema.get("$defs", {})):
                found.add(f"{model.__module__.rsplit('.', 1)[-1]}.{model.__name__}.{name}")

    assert found == {
        # From the UI to the api, never back:
        "llm.ProviderCreate.api_key",
        "llm.ProviderUpdate.api_key",
        "llm.ProviderConnection.api_key",
        # Not keys:
        "llm.RegisteredProviderView.api_key_hint",  # the last characters only, `…a1b2`
        "llm.ProviderInfo.api_key_url",  # where to create a key
        "speech.SpeechModel.key",  # a catalog slug
        "local.SetupItem.key",  # a catalog slug, `whispercpp-small-en-q8`
        "local.LocalChatModel.key",  # a catalog slug, `chat-medium`
        "library.MistakeView.key",  # a mistake-key slug, `past-simple-irregular`
    }


# ---------------------------------------------------------------- published schema


def _typescript(schema: dict[str, Any]) -> str:
    """The TypeScript type `just types` generates for one property."""
    if "$ref" in schema:
        return str(schema["$ref"]).rsplit("/", 1)[-1]
    if "anyOf" in schema:
        return " | ".join(_typescript(branch) for branch in schema["anyOf"])
    if "enum" in schema:
        return " | ".join(json.dumps(value) for value in schema["enum"])
    if schema["type"] == "array":
        return _typescript(schema["items"]) + "[]"
    return str(schema["type"])


@pytest.mark.parametrize(
    ("model", "mode", "fields"),
    [
        pytest.param(
            ProviderCreate,
            "validation",
            {
                "name": "string",
                "kind": "ProviderKind",
                "base_url": "string",
                "api_key?": "string | null",
            },
            id="ProviderCreate",
        ),
        pytest.param(
            ProviderUpdate,
            "validation",
            {"name": "string", "base_url": "string", "api_key?": "string | null"},
            id="ProviderUpdate",
        ),
        pytest.param(
            ProviderConnection,
            "validation",
            {
                "kind": "ProviderKind",
                "base_url": "string",
                "api_key?": "string | null",
                "provider_id?": "string | null",
            },
            id="ProviderConnection",
        ),
        pytest.param(
            TaskInput,
            "validation",
            {
                "provider_id?": "string | null",
                "model?": "string | null",
                "same_as_conversation?": "boolean",
            },
            id="TaskInput",
        ),
        pytest.param(
            TaskTestRequest,
            "validation",
            {"provider_id": "string", "model": "string"},
            id="TaskTestRequest",
        ),
        pytest.param(
            LlmSettingsView,
            "serialization",
            {
                "source": '"environment" | "saved"',
                "providers": "RegisteredProviderView[]",
                "tasks": "TaskView[]",
            },
            id="LlmSettingsView",
        ),
        pytest.param(
            RegisteredProviderView,
            "serialization",
            {
                "id": "string",
                "name": "string",
                "kind": "ProviderKind",
                "base_url": "string",
                "api_key_set": "boolean",
                "api_key_hint": "string | null",
                "from_environment": "boolean",
            },
            id="RegisteredProviderView",
        ),
        pytest.param(
            TaskView,
            "serialization",
            {
                "task": "LlmTask",
                "provider_id": "string | null",
                "model": "string | null",
                "same_as_conversation": "boolean",
            },
            id="TaskView",
        ),
        pytest.param(
            ProviderInUse,
            "serialization",
            {"detail": "string", "tasks": "LlmTask[]"},
            id="ProviderInUse",
        ),
    ],
)
def test_published_schema_gives_the_ui_these_types(
    model: type[BaseModel], mode: JsonSchemaMode, fields: dict[str, str]
) -> None:
    # FastAPI publishes request bodies in validation mode and responses in serialization mode, and
    # `just types` turns them into the UI's TypeScript. `?` marks a field the UI may leave out.
    schema = model.model_json_schema(mode=mode)
    required = set(schema.get("required", []))

    assert schema["additionalProperties"] is False  # a misspelt field fails instead of vanishing
    assert {
        name + ("" if name in required else "?"): _typescript(prop)
        for name, prop in schema["properties"].items()
    } == fields
