"""The container harness itself: the recording mock journals what it receives, and the real
Ollama serves its model."""

from typing import TYPE_CHECKING

import httpx2
import pytest

if TYPE_CHECKING:  # fixture types only: test modules do not import each other at run time
    from containers.conftest import Ollama, WireMock


@pytest.mark.containers
def test_wiremock_records_requests(wiremock: WireMock) -> None:
    wiremock.stub({"request": {"method": "GET", "url": "/ping"}, "response": {"status": 200}})

    response = httpx2.get(f"{wiremock.base_url}/ping")

    assert response.status_code == httpx2.codes.OK
    assert wiremock.requests()[0]["request"]["url"] == "/ping"


@pytest.mark.ollama
def test_ollama_serves_its_model(ollama: Ollama) -> None:
    response = httpx2.get(f"{ollama.base_url}/api/tags")

    response.raise_for_status()
    assert ollama.model in [model["name"] for model in response.json()["models"]]
