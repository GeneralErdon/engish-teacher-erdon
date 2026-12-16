"""Record `local.json`: how the Python api reads the first-run choice, `POST /v1/setup`'s body
(`SetupChoice`), for `packages/contracts/tests/local_validation.rs`.

Run from the repository root, then commit both files:

    uv run python packages/contracts/tests/golden/record_local.py

The body is validated as `record_validation.py` describes: FastAPI's
`TypeAdapter(SetupChoice).validate_python(json.loads(raw), from_attributes=True)`, Python (lax)
mode. Each case is `{"name", "input"}` plus either `"ok"`, the body as `model_dump(mode="json")`,
or `"errors"`, the issues (`loc` relative to the body, `msg`, `type`) in pydantic's order: the
fields in the model's order, then the extra keys in the body's order.

What the app observes is whether a body passes, and each issue's `loc` and `type`; the desktop
app always sends a valid body. The messages are recorded too, because the shared validators of
`vt_contracts::validate` give pydantic's text already.

A local choice without a tier passes here: the service refuses it (422, "Choose the size of the
local chat model.").
"""

import json
from pathlib import Path
from typing import Any

from pydantic import TypeAdapter, ValidationError

from vt_contracts.local import SetupChoice

OUTPUT = Path(__file__).with_name("local.json")

type Case = tuple[str, Any]
"""A case's name and its input (any JSON value)."""

NOT_OBJECTS: list[Case] = [
    ("a JSON array instead of an object", [1, 2]),
    ("an empty JSON array", []),
    ("a JSON string instead of an object", "local"),
    ("an empty JSON string instead of an object", ""),
    ("JSON null instead of an object", None),
    ("a JSON number instead of an object", 42),
    ("a JSON float instead of an object", 1.5),
    ("JSON true instead of an object", True),
    ("JSON false instead of an object", False),
    ("an array holding the body", [{"chat": "local", "tier": "small"}]),
    ("an array of key-value pairs", [["chat", "api"]]),
    ("a JSON-encoded object (a string)", '{"chat": "api"}'),
]

NOT_A_CHOICE: list[Case] = [
    # `Literal` takes only the very strings: no case folding, no stripping, no number.
    ("cloud", "cloud"),
    ("capitalized", "Local"),
    ("upper case", "API"),
    ("a leading space", " local"),
    ("a trailing line break", "api\n"),
    ("empty", ""),
    ("null", None),
    ("an integer", 1),
    ("zero", 0),
    ("a float", 1.5),
    ("true", True),
    ("false", False),
    ("a list of the value", ["local"]),
    ("an empty list", []),
    ("an object", {"chat": "local"}),
    ("an empty object", {}),
    ("a tier", "small"),
]

NOT_A_TIER: list[Case] = [
    ("huge", "huge"),
    ("capitalized", "Small"),
    ("upper case", "LARGE"),
    ("a trailing space", "medium "),
    ("a leading space", " small"),
    ("empty", ""),
    ("an integer", 1),
    ("zero", 0),
    ("a float", 2.0),
    ("true", True),
    ("false", False),
    ("a list of the value", ["small"]),
    ("an empty list", []),
    ("an object", {"tier": "small"}),
    ("an empty object", {}),
    ("a choice", "local"),
    ("the string null", "null"),
]


def setup_choice() -> list[Case]:
    cases: list[Case] = [
        ("local with the large tier", {"chat": "local", "tier": "large"}),
        ("local with the medium tier", {"chat": "local", "tier": "medium"}),
        ("local with the small tier", {"chat": "local", "tier": "small"}),
        ("an API, the tier left out", {"chat": "api"}),
        ("an API with a tier", {"chat": "api", "tier": "small"}),
        ("local without a tier passes here", {"chat": "local"}),
        ("local with a null tier", {"chat": "local", "tier": None}),
        ("an API with a null tier", {"chat": "api", "tier": None}),
        ("the tier before the choice", {"tier": "large", "chat": "local"}),
        ("an empty body", {}),
        ("a tier without a choice", {"tier": "small"}),
        ("a null tier without a choice", {"tier": None}),
        ("a wrong tier without a choice", {"tier": "huge"}),
        ("the choice under another case", {"Chat": "local"}),
        ("a wrong choice and a wrong tier", {"chat": "cloud", "tier": "huge"}),
        ("an extra field", {"chat": "local", "tier": "large", "extra": 1}),
        ("a null extra field", {"chat": "api", "extra": None}),
        ("the tier under another case is extra", {"chat": "api", "Tier": "small"}),
        ("two extra fields, in the body's order", {"z": 1, "chat": "api", "a": 2}),
        ("only an extra field", {"x": 1}),
        (
            "every problem at once",
            {"extra": True, "tier": "huge", "chat": "cloud", "another": []},
        ),
        ("an empty key", {"chat": "api", "": "local"}),
    ]
    cases += [(f"chat: {name}", {"chat": value, "tier": "small"}) for name, value in NOT_A_CHOICE]
    cases += [(f"tier: {name}", {"chat": "local", "tier": value}) for name, value in NOT_A_TIER]
    cases += NOT_OBJECTS
    return cases


BODIES = {"SetupChoice": (SetupChoice, setup_choice())}


def record(model: type[SetupChoice], name: str, value: Any) -> dict[str, Any]:
    # A round trip through JSON text: the api reads `json.loads` of the request.
    body = json.loads(json.dumps(value))
    case: dict[str, Any] = {"name": name, "input": body}
    try:
        validated = TypeAdapter(model).validate_python(body, from_attributes=True)
    except ValidationError as error:
        case["errors"] = [
            {"loc": list(issue["loc"]), "msg": issue["msg"], "type": issue["type"]}
            for issue in error.errors(include_url=False)
        ]
    else:
        case["ok"] = validated.model_dump(mode="json")
    return case


def main() -> None:
    golden: dict[str, list[dict[str, Any]]] = {}
    for body, (model, cases) in BODIES.items():
        names = [name for name, _ in cases]
        duplicates = sorted({name for name in names if names.count(name) > 1})
        assert not duplicates, f"{body}: duplicate case names {duplicates}"
        golden[body] = [record(model, name, value) for name, value in cases]
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    for body, cases_out in golden.items():
        refused = sum("errors" in case for case in cases_out)
        print(f"{body}: {len(cases_out)} cases ({len(cases_out) - refused} ok, {refused} refused)")


if __name__ == "__main__":
    main()
