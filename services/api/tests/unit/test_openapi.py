import json
from pathlib import Path

import pytest

from vt_api import openapi


def test_schema_is_deterministic_and_lists_the_llm_api() -> None:
    first, second = openapi.schema_json(), openapi.schema_json()

    assert first == second
    assert first.endswith("}\n")
    assert "/v1/llm/settings" in json.loads(first)["paths"]


def test_writes_to_a_file(tmp_path: Path) -> None:
    target = tmp_path / "openapi.json"

    openapi.main([str(target)])

    assert target.read_text(encoding="utf-8") == openapi.schema_json()


def test_writes_to_stdout(capsys: pytest.CaptureFixture[str]) -> None:
    openapi.main([])

    assert capsys.readouterr().out == openapi.schema_json()


def test_reads_the_command_line(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    target = tmp_path / "schema.json"
    monkeypatch.setattr("sys.argv", ["vt-api-openapi", str(target)])

    openapi.main()

    assert target.exists()


def test_openapi_lists_notebook_routes() -> None:
    paths = json.loads(openapi.schema_json())["paths"]
    operations = {
        (path, method)
        for path, item in paths.items()
        if path.startswith("/v1/notebook")
        for method in item
    }

    assert operations == {
        ("/v1/notebook", "get"),
        ("/v1/notebook", "put"),
        ("/v1/notebook/requests", "post"),
        ("/v1/notebook/requests/{request_id}", "delete"),
        ("/v1/notebook/folders", "get"),
    }
    assert all(paths[path][method]["tags"] == ["notebook"] for path, method in operations)

    def body(path: str, method: str, status: str) -> dict[str, object]:
        schema: dict[str, object] = paths[path][method]["responses"][status]["content"][
            "application/json"
        ]["schema"]
        return schema

    def refs(schema: dict[str, object]) -> set[object]:
        options = schema.get("anyOf", [schema])
        assert isinstance(options, list)
        return {option["$ref"] for option in options}

    view = {"$ref": "#/components/schemas/NotebookView"}
    problem = "#/components/schemas/ProblemDetail"
    validation = "#/components/schemas/ValidationProblem"
    assert body("/v1/notebook", "get", "200") == view
    assert body("/v1/notebook", "put", "200") == view
    assert body("/v1/notebook/requests", "post", "202") == view
    assert "200" not in paths["/v1/notebook/requests"]["post"]["responses"]
    assert body("/v1/notebook/requests/{request_id}", "delete", "200") == view
    # 422: an invalid folder (PUT), a folder that refuses the request (POST), or a malformed
    # body; 404: no failed request with that id.
    assert refs(body("/v1/notebook", "put", "422")) == {problem, validation}
    assert refs(body("/v1/notebook/requests", "post", "422")) == {problem, validation}
    assert refs(body("/v1/notebook/requests/{request_id}", "delete", "404")) == {problem}
    # DELETE rewrites `state.json` too: a folder that refuses it is a 422 with the reason.
    assert refs(body("/v1/notebook/requests/{request_id}", "delete", "422")) == {
        problem,
        validation,
    }
    # GET takes no input: it never answers 422.
    assert "422" not in paths["/v1/notebook"]["get"]["responses"]
    # The folder browser: a listing, or 422 for a path that is not a readable folder.
    assert body("/v1/notebook/folders", "get", "200") == {
        "$ref": "#/components/schemas/FolderListing"
    }
    assert problem in refs(body("/v1/notebook/folders", "get", "422"))
    # The request bodies are the contracts.
    request_bodies = {
        (path, method): paths[path][method]["requestBody"]["content"]["application/json"]["schema"][
            "$ref"
        ]
        for path, method in [("/v1/notebook", "put"), ("/v1/notebook/requests", "post")]
    }
    assert request_bodies == {
        ("/v1/notebook", "put"): "#/components/schemas/NotebookSettings",
        ("/v1/notebook/requests", "post"): "#/components/schemas/MaterialRequest",
    }
