import pytest
from fastapi.testclient import TestClient
from pydantic import ValidationError

from vt_pron import __version__
from vt_pron.app import create_app
from vt_pron.health import HealthResponse


def test_healthz() -> None:
    with TestClient(create_app()) as client:
        response = client.get("/healthz")

    assert response.status_code == 200
    assert response.json() == {"status": "ok", "service": "pron", "version": __version__}
    assert HealthResponse.model_validate_json(response.content) == HealthResponse(
        status="ok", service="pron", version=__version__
    )


def test_the_health_model_is_pron_s_own_and_strict() -> None:
    health = HealthResponse(status="ok", service="pron", version="1.2.3")

    with pytest.raises(ValidationError):
        health.version = "9.9.9"  # type: ignore[misc]
    for answer in (
        {"status": "ok", "service": "pron", "version": "1.2.3", "loaded": True},
        {"status": "down", "service": "pron", "version": "1.2.3"},
        {"status": "ok", "service": "api", "version": "1.2.3"},
    ):
        with pytest.raises(ValidationError):
            HealthResponse.model_validate(answer)
