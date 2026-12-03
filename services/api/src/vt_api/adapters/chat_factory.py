"""Builds the `ChatModel` adapter for a provider's wire protocol."""

from collections.abc import AsyncIterator, Sequence

import anthropic
import httpx2
import openai

from vt_api.adapters.anthropic_chat import AnthropicChatModel
from vt_api.adapters.openai_chat import OllamaChatModel, OpenAIChatModel
from vt_api.domain.llm import ChatMessage, ProviderConfig
from vt_api.ports.llm import ChatModel, ChatModelFactory

NO_KEY = "none"
"""Sent when a provider needs no key. Never leave the SDKs without one: they would fall back
to `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` from the environment and send it to this server."""


class SdkChatModelFactory:
    """Owns the HTTP connection pools; one SDK client per call is cheap on top of them."""

    def __init__(
        self,
        *,
        openai_http: httpx2.AsyncClient,
        anthropic_http: httpx2.AsyncClient,
        timeout_s: float = 30.0,
        max_retries: int = 1,
        local_base_url: str | None = None,
        local_http: httpx2.AsyncClient | None = None,
    ) -> None:
        """`local_base_url`: the local router of the all-in-one app, whose model errors come
        with a hint to pick a smaller model. `local_http` carries its requests: one that never
        goes through a proxy, so the router's key stays on this computer."""
        self._local_base_url = local_base_url.rstrip("/") if local_base_url else None
        self._local_http = local_http
        self._openai_http = openai_http
        self._anthropic_http = anthropic_http
        self._timeout_s = timeout_s
        self._max_retries = max_retries

    def __call__(self, provider: ProviderConfig) -> ChatModel:
        api_key = provider.api_key.get_secret_value() or NO_KEY
        match provider.protocol:
            case "anthropic":
                client = anthropic.AsyncAnthropic(
                    api_key=api_key,
                    base_url=provider.base_url,
                    http_client=self._anthropic_http,
                    timeout=self._timeout_s,
                    max_retries=self._max_retries,
                )
                return AnthropicChatModel(client, provider.model)
            case "ollama":
                # Ollama's root is documented without /v1; accept it either way.
                root = provider.base_url.removesuffix("/v1")
                return OllamaChatModel(
                    self._openai(api_key, f"{root}/v1"),
                    provider.model,
                    http=self._openai_http,
                    root=root,
                )
            case _:  # "openai"
                return OpenAIChatModel(
                    self._openai(api_key, provider.base_url),
                    provider.model,
                    memory_hint=provider.base_url.rstrip("/") == self._local_base_url,
                )

    def _openai(self, api_key: str, base_url: str) -> openai.AsyncOpenAI:
        local = self._local_http is not None and base_url.rstrip("/") == self._local_base_url
        client = openai.AsyncOpenAI(
            api_key=api_key,
            base_url=base_url,
            http_client=self._local_http if local and self._local_http else self._openai_http,
            timeout=self._timeout_s,
            max_retries=self._max_retries,
        )
        # The SDK fills these from OPENAI_ORG_ID / OPENAI_PROJECT_ID; they belong to OpenAI only,
        # and the settings screen is the single source of what is sent.
        client.organization = None
        client.project = None
        return client

    async def aclose(self) -> None:
        await self._openai_http.aclose()
        await self._anthropic_http.aclose()
        if self._local_http is not None:
            await self._local_http.aclose()


class HidingChatModelFactory:
    """The local router serves the voice too: its model list for chat leaves `hidden` out.
    Every other provider, and every chat, passes through."""

    def __init__(self, inner: ChatModelFactory, base_url: str, hidden: frozenset[str]) -> None:
        self._inner = inner
        self._base_url = base_url.rstrip("/")
        self._hidden = hidden

    def __call__(self, provider: ProviderConfig) -> ChatModel:
        model = self._inner(provider)
        if provider.base_url.rstrip("/") != self._base_url:
            return model
        return _Hiding(model, self._hidden)


class _Hiding:
    def __init__(self, inner: ChatModel, hidden: frozenset[str]) -> None:
        self._inner = inner
        self._hidden = hidden

    def stream(
        self, messages: Sequence[ChatMessage], *, max_tokens: int | None = None
    ) -> AsyncIterator[str]:
        return self._inner.stream(messages, max_tokens=max_tokens)

    async def list_models(self) -> list[str]:
        return [model for model in await self._inner.list_models() if model not in self._hidden]
