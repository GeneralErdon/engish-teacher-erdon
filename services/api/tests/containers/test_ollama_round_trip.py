"""One real round trip through a real Ollama: the api registers it, lists its models and streams
a reply from the smallest model it serves, on the CPU."""

from typing import TYPE_CHECKING

import httpx2
import pytest

from vt_contracts.llm import ConnectionTestResult, LlmSettingsView, ModelList

if TYPE_CHECKING:  # fixture types only: test modules do not import each other at run time
    from containers.conftest import Ollama, StartApi

NAME = "Ollama (container)"


@pytest.mark.ollama
def test_real_ollama_lists_and_streams(ollama: Ollama, start_api: StartApi) -> None:
    """The `ollama` preset takes Ollama's root, without `/v1`. The connection test waits up to
    the service's own limit (60 s) for the complete reply, which CPU inference needs."""
    api = start_api({})
    body = {"name": NAME, "kind": "ollama", "base_url": ollama.base_url}

    registered = api.post("/v1/llm/providers", json=body)
    assert registered.status_code == httpx2.codes.OK, registered.text
    view = LlmSettingsView.model_validate_json(registered.content)
    [provider] = [provider for provider in view.providers if provider.name == NAME]
    assert (provider.kind, provider.base_url, provider.api_key_set) == (
        "ollama",
        ollama.base_url,
        False,
    )

    listed = api.get(f"/v1/llm/providers/{provider.id}/models")
    assert listed.status_code == httpx2.codes.OK, listed.text
    assert ollama.model in ModelList.model_validate_json(listed.content).models

    tested = api.post("/v1/llm/test", json={"provider_id": provider.id, "model": ollama.model})
    assert tested.status_code == httpx2.codes.OK, tested.text
    result = ConnectionTestResult.model_validate_json(tested.content)
    assert result.ok, result.error
    assert result.reply
    assert result.reply.strip() == result.reply
    assert result.latency_ms is not None
    assert result.latency_ms > 0
