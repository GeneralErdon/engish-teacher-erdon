"""Chat model (LLM) settings: the `/v1/llm/*` REST API between the UI and `api`.

The user registers providers (a preset, a URL and an optional API key, entered once) and gives
each AI task a provider and a model. The environment's `VT_LLM_*` provider is a built-in,
read-only entry with the id `ENVIRONMENT_PROVIDER_ID`.

API keys travel only from the UI to the api (`ProviderCreate`, `ProviderUpdate`,
`ProviderConnection`). Nothing the api returns ever contains one: `RegisteredProviderView` says
whether a key is saved and shows its last characters.
"""

from typing import Annotated, Final, Literal, Self

from pydantic import (
    AfterValidator,
    AnyHttpUrl,
    BaseModel,
    BeforeValidator,
    ConfigDict,
    Field,
    StringConstraints,
    TypeAdapter,
    WithJsonSchema,
    model_validator,
)

type ProviderKind = Literal[
    "ollama",
    "ollama_cloud",
    "openai",
    "anthropic",
    "gemini",
    "openai_compatible",
    "anthropic_compatible",
]
"""A preset: which wire protocol to speak, the default URL, and whether a key is needed."""

type WireProtocol = Literal["openai", "ollama", "anthropic"]
"""`openai`: Chat Completions. `ollama`: Chat Completions under `/v1` plus Ollama's model list.
`anthropic`: the Messages API."""

type ApiKeyPolicy = Literal["required", "optional"]

type LlmTask = Literal["conversation", "corrections", "notes", "material"]
"""An AI task with its own provider and model."""

LLM_TASKS: tuple[LlmTask, ...] = ("conversation", "corrections", "notes", "material")
"""Every task, in display order."""

ENVIRONMENT_PROVIDER_ID: Final = "environment"
"""The id of the built-in provider made from the `VT_LLM_*` variables."""


_HTTP_URL: TypeAdapter[AnyHttpUrl] = TypeAdapter(AnyHttpUrl)


def _http_url(value: str) -> str:
    return str(_HTTP_URL.validate_python(value)).rstrip("/")


BaseUrl = Annotated[
    str,
    AfterValidator(_http_url),
    WithJsonSchema({"type": "string", "format": "uri", "minLength": 1, "maxLength": 2083}),
]
"""An http(s) URL, stored without a trailing slash."""

ModelName = Annotated[str, Field(min_length=1, max_length=200, pattern=r"^\S+$")]

ProviderName = Annotated[str, StringConstraints(strip_whitespace=True, min_length=1, max_length=60)]
"""What the user calls a registered provider; unique without regard to case."""

ProviderId = Annotated[str, Field(min_length=1, max_length=40, pattern=r"^[A-Za-z0-9_-]+$")]


def _strip_key(value: object) -> object:
    return value.strip() if isinstance(value, str) else value


def _header_safe_key(value: str) -> str:
    # Printable ASCII only: a key goes into an HTTP header, which cannot carry a space, a control
    # character or a pasted zero-width space or curly quote. The message never repeats the key.
    if any(not "!" <= char <= "~" for char in value):
        msg = "An API key has no spaces or special characters inside: paste it again."
        raise ValueError(msg)
    return value


ApiKey = (
    Annotated[
        str,
        BeforeValidator(_strip_key),
        Field(max_length=500),
        AfterValidator(_header_safe_key),
    ]
    | None
)
"""`None` keeps (or reuses) the saved key, `""` (or only spaces) removes it, anything else
replaces it. Surrounding whitespace, as a paste brings, is dropped."""


class _Frozen(BaseModel):
    # Validation errors never quote the input: a request body may carry an API key.
    model_config = ConfigDict(frozen=True, extra="forbid", hide_input_in_errors=True)


class ProviderInfo(_Frozen):
    """One entry of `GET /v1/llm/presets`: what the settings form needs to render a preset."""

    kind: ProviderKind
    label: str
    description: str
    protocol: WireProtocol
    default_base_url: str
    """Empty when the user must type it (custom endpoints)."""
    base_url_hint: str
    api_key: ApiKeyPolicy
    api_key_url: str | None
    """Where to create a key, if the provider issues them."""
    suggested_model: str
    """A sensible first choice; empty when it depends on what the user has installed."""


class RegisteredProviderView(_Frozen):
    """A registered provider, without its key."""

    id: str
    name: str
    kind: ProviderKind
    base_url: str
    api_key_set: bool
    api_key_hint: str | None
    """Last characters of the saved key (`…a1b2`), so the user can tell keys apart."""
    from_environment: bool
    """The built-in provider from the `VT_LLM_*` variables: read-only."""


class TaskView(_Frozen):
    """Which provider and model a task uses, or that it follows the conversation."""

    task: LlmTask
    provider_id: str | None
    model: str | None
    same_as_conversation: bool


class LlmSettingsView(_Frozen):
    """Body of `GET`/`DELETE /v1/llm/settings` and of every settings change."""

    source: Literal["environment", "saved"]
    """`environment`: nothing saved from the UI yet, the `VT_LLM_*` variables apply."""
    providers: list[RegisteredProviderView]
    """The environment's provider first, then the registered ones in creation order."""
    tasks: list[TaskView]
    """Every task, in `LLM_TASKS` order."""


class ProviderCreate(_Frozen):
    """Body of `POST /v1/llm/providers`: register a provider."""

    name: ProviderName
    kind: ProviderKind
    base_url: BaseUrl
    api_key: ApiKey = None


class ProviderUpdate(_Frozen):
    """Body of `PUT /v1/llm/providers/{id}`: the whole provider again; its preset never changes.

    A new `base_url` without a new key drops the saved key: a key is never sent to a server it
    was not entered for.
    """

    name: ProviderName
    base_url: BaseUrl
    api_key: ApiKey = None


class ProviderConnection(_Frozen):
    """Enough to reach a provider that may not be saved yet: body of `POST /v1/llm/models`."""

    kind: ProviderKind
    base_url: BaseUrl
    api_key: ApiKey = None
    """`None` reuses the saved key of `provider_id`, but only for that same `base_url`."""
    provider_id: ProviderId | None = None
    """The registered provider being edited, if any."""


class TaskInput(_Frozen):
    """Body of `PUT /v1/llm/tasks/{task}`: a provider and a model, or follow the conversation."""

    provider_id: ProviderId | None = None
    model: ModelName | None = None
    same_as_conversation: bool = False

    @model_validator(mode="after")
    def _one_form(self) -> Self:
        if self.same_as_conversation:
            if self.provider_id is not None or self.model is not None:
                msg = "same_as_conversation takes no provider_id or model"
                raise ValueError(msg)
        elif self.provider_id is None or self.model is None:
            msg = "give both provider_id and model, or same_as_conversation"
            raise ValueError(msg)
        return self


class TaskTestRequest(_Frozen):
    """Body of `POST /v1/llm/test`: try a registered provider with a model, before saving."""

    provider_id: ProviderId
    model: ModelName


class ModelList(_Frozen):
    """A provider's model ids exactly as it expects them, sorted."""

    models: list[str]


class ConnectionTestResult(_Frozen):
    """Body of `POST /v1/llm/test`. A failed test is a normal result (`ok=False`), not an error."""

    ok: bool
    latency_ms: int | None = None
    """Time to the complete reply."""
    reply: str | None = None
    error: str | None = None


class ProblemDetail(_Frozen):
    """Error body (`{"detail": ...}`), as FastAPI's `HTTPException` renders it."""

    detail: str


class ValidationIssue(_Frozen):
    """One reason a request was refused before it reached the settings: where, and why."""

    loc: list[str | int]
    msg: str
    type: str


class ValidationProblem(_Frozen):
    """422 body for a request that is malformed. Unlike FastAPI's default, it never repeats the
    request (no `input`): a body may carry an API key."""

    detail: list[ValidationIssue]


class ProviderInUse(_Frozen):
    """409 body of `DELETE /v1/llm/providers/{id}`: the provider is used by these tasks."""

    detail: str
    tasks: list[LlmTask]
