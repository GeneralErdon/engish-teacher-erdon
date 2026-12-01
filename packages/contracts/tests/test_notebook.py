import json
from typing import Any

import pytest
from pydantic import BaseModel, ValidationError
from pydantic.json_schema import JsonSchemaMode

from vt_contracts.notebook import (
    FailedRequestView,
    MaterialRequest,
    NotebookSettings,
    NotebookView,
)

# ---------------------------------------------------------------- settings


def test_notebook_settings_strip_and_bound() -> None:
    assert NotebookSettings(folder="  /a  ").folder == "/a"
    assert NotebookSettings(folder="").folder is None  # an empty field means the environment's
    assert NotebookSettings(folder="/" + "a" * 1023).folder == "/" + "a" * 1023

    with pytest.raises(ValidationError):
        NotebookSettings(folder="/" + "a" * 1024)  # 1025 characters
    with pytest.raises(ValidationError):
        NotebookSettings.model_validate({"folder": "/a", "auto_material": False, "extra": 1})


def test_notebook_settings_default_to_the_environment_and_only_what_is_asked() -> None:
    # Spec: `folder` null means `VT_NOTES_DIR`; "Automatic material" is off until switched on.
    settings = NotebookSettings()

    assert (settings.folder, settings.auto_material) == (None, False)
    assert NotebookSettings.model_validate({"folder": None, "auto_material": True}) == (
        NotebookSettings(folder=None, auto_material=True)
    )


@pytest.mark.parametrize("blank", ["   ", "\t", " \n "], ids=["spaces", "tab", "newline"])
def test_a_folder_of_only_whitespace_means_the_environment(blank: str) -> None:
    # A cleared field that kept a stray space is still a cleared field, not a folder named " ".
    assert NotebookSettings(folder=blank).folder is None


def test_the_folder_bound_counts_after_trimming() -> None:
    folder = "/" + "a" * 1023

    assert NotebookSettings(folder="  " + folder + "  ").folder == folder


def test_the_settings_body_reads_from_json_as_the_route_will() -> None:
    # `PUT /v1/notebook` parses JSON: a cleared field may arrive as "", "  " or null.
    for body in ('{"folder": ""}', '{"folder": "   "}', '{"folder": null}', "{}"):
        assert NotebookSettings.model_validate_json(body).folder is None
    body = '{"folder": " /srv/notes ", "auto_material": true}'
    saved = NotebookSettings.model_validate_json(body)

    assert (saved.folder, saved.auto_material) == ("/srv/notes", True)


@pytest.mark.parametrize("folder", [5, True, ["/a"], {"path": "/a"}])
def test_a_folder_that_is_not_text_is_refused(folder: object) -> None:
    # Never coerced into a path such as "5" or "True".
    with pytest.raises(ValidationError):
        NotebookSettings.model_validate({"folder": folder})


def test_the_folder_bound_counts_characters_not_bytes() -> None:
    # A Spanish learner's folder ("/home/josé/apuntes-de-inglés") takes two bytes per accent.
    folder = "/" + "é" * 1023

    assert NotebookSettings(folder=folder).folder == folder
    with pytest.raises(ValidationError):
        NotebookSettings(folder=folder + "é")


def test_the_folder_keeps_its_inner_spaces() -> None:
    # Only the ends are trimmed: "My notes" is a folder name, not a typo.
    assert NotebookSettings(folder=" /home/learner/My notes ").folder == "/home/learner/My notes"


def test_notebook_settings_are_frozen() -> None:
    settings = NotebookSettings(folder="/a")

    with pytest.raises(ValidationError):
        settings.folder = "/b"  # type: ignore[misc]


# ---------------------------------------------------------------- material requests


def test_material_request_is_trimmed_and_bounded() -> None:
    assert MaterialRequest(text="  x ").text == "x"
    assert MaterialRequest(text="x" * 500).text == "x" * 500

    for text in ("", "   ", "x" * 501):
        with pytest.raises(ValidationError):
            MaterialRequest(text=text)


def test_the_request_bound_counts_after_trimming() -> None:
    # Global Constraints: "1 to 500 characters, trimmed".
    assert MaterialRequest(text="  " + "x" * 500 + "\n").text == "x" * 500


def test_the_request_keeps_the_learners_words_inside() -> None:
    # The learner's words, as typed: only the ends are trimmed, lines and spaces inside stay.
    text = "  Ejercicios de phrasal verbs\n  con 'get'  "

    assert MaterialRequest(text=text).text == "Ejercicios de phrasal verbs\n  con 'get'"


def test_the_request_bound_counts_characters_not_bytes() -> None:
    assert MaterialRequest(text="ñ" * 500).text == "ñ" * 500
    with pytest.raises(ValidationError):
        MaterialRequest(text="ñ" * 501)


def test_the_request_reads_from_json_as_the_route_will() -> None:
    assert MaterialRequest.model_validate_json('{"text": " A guide to the past simple "}') == (
        MaterialRequest(text="A guide to the past simple")
    )
    with pytest.raises(ValidationError):
        MaterialRequest.model_validate_json('{"text": " \\n\\t "}')


@pytest.mark.parametrize(
    "fields",
    [{}, {"text": None}, {"text": 42}, {"text": "Exercises on phrasal verbs", "extra": 1}],
    ids=["missing", "null", "a number", "unknown field"],
)
def test_material_request_needs_its_text_and_nothing_else(fields: dict[str, object]) -> None:
    with pytest.raises(ValidationError):
        MaterialRequest.model_validate(fields)


# ---------------------------------------------------------------- the view


def _view(**changes: object) -> NotebookView:
    fields: dict[str, object] = {
        "folder": "/home/learner/notes",
        "folder_source": "environment",
        "auto_material": False,
        "pending_notes": 0,
        "pending_requests": 0,
        "failed_requests": [],
        "last_error": None,
        "state_rebuilt": False,
    }
    return NotebookView.model_validate(fields | changes)


def test_notebook_view_round_trips_through_json() -> None:
    view = _view(
        folder="/srv/notes",
        folder_source="saved",
        auto_material=True,
        pending_notes=2,
        pending_requests=1,
        failed_requests=[
            FailedRequestView(id="r1", text="A guide to the past simple", error="Material failed")
        ],
        last_error="The saved folder could not be written, the note went to /srv/fallback.",
        state_rebuilt=True,
    )

    assert NotebookView.model_validate_json(view.model_dump_json()) == view
    assert view.failed_requests[0].text == "A guide to the past simple"


@pytest.mark.parametrize("source", ["saved", "environment"])
def test_the_folder_comes_from_the_settings_or_the_environment(source: str) -> None:
    assert _view(folder_source=source).folder_source == source


def test_the_folder_source_is_one_of_two() -> None:
    with pytest.raises(ValidationError):
        _view(folder_source="default")


def test_views_are_frozen() -> None:
    view = _view()
    failed = FailedRequestView(id="r1", text="x", error="y")

    with pytest.raises(ValidationError):
        view.pending_notes = 3  # type: ignore[misc]
    with pytest.raises(ValidationError):
        failed.error = "z"  # type: ignore[misc]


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
            NotebookSettings,
            "validation",
            {"folder?": "string | null", "auto_material?": "boolean"},
            id="NotebookSettings",
        ),
        pytest.param(MaterialRequest, "validation", {"text": "string"}, id="MaterialRequest"),
        pytest.param(
            NotebookView,
            "serialization",
            {
                "folder": "string",
                "folder_source": '"saved" | "environment"',
                "auto_material": "boolean",
                "pending_notes": "integer",
                "pending_requests": "integer",
                "failed_requests": "FailedRequestView[]",
                "last_error": "string | null",
                "state_rebuilt": "boolean",
            },
            id="NotebookView",
        ),
        pytest.param(
            FailedRequestView,
            "serialization",
            {"id": "string", "text": "string", "error": "string"},
            id="FailedRequestView",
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

    assert {
        name + ("" if name in required else "?"): _typescript(prop)
        for name, prop in schema["properties"].items()
    } == fields


def test_published_schema_carries_the_limits() -> None:
    # The UI's form can only mirror the limits the published schema states.
    folder = NotebookSettings.model_json_schema(mode="validation")["properties"]["folder"]
    text = MaterialRequest.model_json_schema(mode="validation")["properties"]["text"]

    assert {"type": "string", "maxLength": 1024}.items() <= folder["anyOf"][0].items()
    assert {"type": "string", "minLength": 1, "maxLength": 500}.items() <= text.items()


@pytest.mark.parametrize("model", [NotebookSettings, MaterialRequest])
def test_request_bodies_refuse_misspelt_fields(model: type[BaseModel]) -> None:
    # A misspelt field fails instead of vanishing (`extra="forbid"`).
    assert model.model_json_schema(mode="validation")["additionalProperties"] is False
