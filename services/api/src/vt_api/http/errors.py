"""The body of a 422 for a malformed request: where and why, never the request itself."""

from fastapi import Request, status
from fastapi.exceptions import RequestValidationError
from fastapi.responses import JSONResponse

from vt_contracts.llm import ValidationIssue, ValidationProblem


async def validation_problem(_request: Request, error: Exception) -> JSONResponse:
    """FastAPI's default 422 repeats the offending input, and a request body may carry an API
    key: this one keeps only where the problem is and what it is."""
    if not isinstance(error, RequestValidationError):  # pragma: no cover - registered for it
        raise error
    problem = ValidationProblem(
        detail=[
            ValidationIssue(loc=list(issue["loc"]), msg=issue["msg"], type=issue["type"])
            for issue in error.errors()
        ]
    )
    return JSONResponse(problem.model_dump(mode="json"), status.HTTP_422_UNPROCESSABLE_CONTENT)
