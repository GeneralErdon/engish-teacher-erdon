"""The models' JSON answers: parsed leniently (code fences, prose around the object), validated
strictly. A failure names its first problem in one short line, which the retry prompt quotes."""

import json
import re

from pydantic import BaseModel, ValidationError

_FENCE = re.compile(r"```[a-zA-Z]*\s*\n?(.*?)```", re.DOTALL)
_MAX_MESSAGE = 280


class AnswerParseError(ValueError):
    """The answer held no object of the expected shape."""


def _one_line(text: str) -> str:
    line = " ".join(text.split())
    return line if len(line) <= _MAX_MESSAGE else line[: _MAX_MESSAGE - 1] + "…"


def _problem(error: ValidationError) -> str:
    first = error.errors(include_input=False, include_url=False)[0]
    where = ".".join(str(part) for part in first["loc"]) or "the answer"
    more = f" (and {error.error_count() - 1} more problems)" if error.error_count() > 1 else ""
    return f"{where}: {first['msg']}{more}"


def parse_json_answer[T: BaseModel](raw: str, model: type[T]) -> T:
    fenced = _FENCE.search(raw)
    text = fenced.group(1) if fenced else raw
    start, end = text.find("{"), text.rfind("}")
    if start == -1 or end < start:
        msg = "The answer has no JSON object."
        raise AnswerParseError(msg)
    try:
        data = json.loads(text[start : end + 1])
    except json.JSONDecodeError as error:
        raise AnswerParseError(_one_line(f"The JSON is not valid: {error.msg}.")) from None
    except ValueError, RecursionError:
        # Numbers past Python's digit limit, nesting deeper than the parser goes.
        msg = "The JSON is too large or too deeply nested to read."
        raise AnswerParseError(msg) from None
    try:
        return model.model_validate(data)
    except ValidationError as error:
        raise AnswerParseError(_one_line(_problem(error))) from None
    except RecursionError:
        msg = "The JSON is nested too deeply."
        raise AnswerParseError(msg) from None
