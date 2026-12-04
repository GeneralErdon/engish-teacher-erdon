"""`/v1/llm/*`: the provider presets, the registry of providers, the provider and model of each
task, model lists and connection tests. Every change answers with the whole settings view."""

from typing import Annotated, Any

from fastapi import APIRouter, Depends, HTTPException, Request, status
from fastapi.responses import JSONResponse

from vt_api.domain.llm import (
    InvalidSettingsError,
    ProviderError,
    ProviderInUseError,
    UnknownProviderError,
)
from vt_api.services.llm import LlmService
from vt_contracts.llm import (
    ConnectionTestResult,
    LlmSettingsView,
    LlmTask,
    ModelList,
    ProblemDetail,
    ProviderConnection,
    ProviderCreate,
    ProviderInfo,
    ProviderInUse,
    ProviderUpdate,
    TaskInput,
    TaskTestRequest,
    ValidationProblem,
)

router = APIRouter(prefix="/v1/llm", tags=["llm"])


def _llm_service(request: Request) -> LlmService:
    service: LlmService = request.app.state.container.llm
    return service


Llm = Annotated[LlmService, Depends(_llm_service)]

type _Responses = dict[int | str, dict[str, Any]]
_MALFORMED: _Responses = {status.HTTP_422_UNPROCESSABLE_CONTENT: {"model": ValidationProblem}}
"""A malformed request (see `http.errors`)."""
_INVALID: _Responses = {
    status.HTTP_422_UNPROCESSABLE_CONTENT: {"model": ProblemDetail | ValidationProblem}
}
"""A malformed request, or settings the rules refuse (`InvalidSettingsError`)."""
_UNKNOWN: _Responses = {status.HTTP_404_NOT_FOUND: {"model": ProblemDetail}}
_IN_USE: _Responses = {status.HTTP_409_CONFLICT: {"model": ProviderInUse}}
_PROVIDER_FAILED: _Responses = {status.HTTP_502_BAD_GATEWAY: {"model": ProblemDetail}}


def _unknown(error: UnknownProviderError) -> HTTPException:
    return HTTPException(status.HTTP_404_NOT_FOUND, error.message)


def _invalid(error: InvalidSettingsError) -> HTTPException:
    return HTTPException(status.HTTP_422_UNPROCESSABLE_CONTENT, str(error))


@router.get("/presets")
async def list_presets(llm: Llm) -> list[ProviderInfo]:
    """Every provider preset, in display order."""
    return llm.presets()


@router.get("/settings")
async def get_settings(llm: Llm) -> LlmSettingsView:
    return await llm.view()


@router.delete("/settings")
async def reset_settings(llm: Llm) -> LlmSettingsView:
    """Forget every saved provider, key and task: the environment applies again."""
    return await llm.reset()


@router.post("/providers", responses=_INVALID)
async def add_provider(body: ProviderCreate, llm: Llm) -> LlmSettingsView:
    """Register a provider; its key is entered once and used by every task that picks it."""
    try:
        return await llm.add_provider(body)
    except InvalidSettingsError as error:
        raise _invalid(error) from error


@router.put("/providers/{provider_id}", responses={**_UNKNOWN, **_INVALID})
async def update_provider(provider_id: str, body: ProviderUpdate, llm: Llm) -> LlmSettingsView:
    """Change a provider's name, URL or key. A new URL without a new key drops the saved key."""
    try:
        return await llm.update_provider(provider_id, body)
    except UnknownProviderError as error:
        raise _unknown(error) from error
    except InvalidSettingsError as error:
        raise _invalid(error) from error


@router.delete(
    "/providers/{provider_id}",
    responses={**_UNKNOWN, **_IN_USE, **_INVALID},
    response_model=LlmSettingsView,
)
async def remove_provider(provider_id: str, llm: Llm) -> LlmSettingsView | JSONResponse:
    """Delete a provider and its key. Refused (409) while a task uses it."""
    try:
        return await llm.remove_provider(provider_id)
    except UnknownProviderError as error:
        raise _unknown(error) from error
    except ProviderInUseError as error:  # before `InvalidSettingsError`, its base class
        body = ProviderInUse(detail=str(error), tasks=list(error.tasks))
        return JSONResponse(body.model_dump(mode="json"), status.HTTP_409_CONFLICT)
    except InvalidSettingsError as error:
        raise _invalid(error) from error


@router.get(
    "/providers/{provider_id}/models", responses={**_UNKNOWN, **_PROVIDER_FAILED, **_MALFORMED}
)
async def provider_models(provider_id: str, llm: Llm) -> ModelList:
    """A registered provider's models, asked with its saved key."""
    try:
        return ModelList(models=await llm.provider_models(provider_id))
    except UnknownProviderError as error:
        raise _unknown(error) from error
    except ProviderError as error:
        raise HTTPException(status.HTTP_502_BAD_GATEWAY, error.message) from error


@router.post("/models", responses={**_PROVIDER_FAILED, **_MALFORMED})
async def list_models(body: ProviderConnection, llm: Llm) -> ModelList:
    """The models of a connection that may not be saved yet, to check a key before saving.
    POST because the body may carry an API key."""
    try:
        return ModelList(models=await llm.list_models(body))
    except ProviderError as error:
        raise HTTPException(status.HTTP_502_BAD_GATEWAY, error.message) from error


@router.put("/tasks/{task}", responses={**_UNKNOWN, **_INVALID})
async def assign_task(task: LlmTask, body: TaskInput, llm: Llm) -> LlmSettingsView:
    """Give a task a provider and a model, or make it follow the conversation."""
    try:
        return await llm.assign_task(task, body)
    except UnknownProviderError as error:
        raise _unknown(error) from error
    except InvalidSettingsError as error:
        raise _invalid(error) from error


@router.post("/test", responses={**_UNKNOWN, **_MALFORMED})
async def test_connection(body: TaskTestRequest, llm: Llm) -> ConnectionTestResult:
    """Ask a registered provider's model for one short sentence and time it."""
    try:
        return await llm.test(body)
    except UnknownProviderError as error:
        raise _unknown(error) from error
