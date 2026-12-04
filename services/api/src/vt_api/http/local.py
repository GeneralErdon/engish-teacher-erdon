"""Local mode only (the all-in-one app): `/v1/system` (this computer's hardware and the chat model
it is fit for), `/v1/setup` (the first run) and `/v1/llm/local-models` (the chat tiers "This
computer" serves). Docker mounts none of them; the OpenAPI schema always lists them."""

from collections.abc import Callable, Coroutine
from typing import Annotated, Any

from fastapi import APIRouter, Depends, HTTPException, Request, Response, status
from fastapi.routing import APIRoute

from vt_api.domain.speech import SpeechSettingsError
from vt_api.services.local_models import LocalModelsService
from vt_api.services.setup import SetupService
from vt_api.services.system import SystemService
from vt_contracts.llm import ProblemDetail, ValidationProblem
from vt_contracts.local import LocalChatModels, SetupChoice, SetupState, SystemReport


class _LocalRoute(APIRoute):
    """Answers a service's refusal (`SpeechSettingsError`) with its own status and message."""

    def get_route_handler(self) -> Callable[[Request], Coroutine[Any, Any, Response]]:
        handler = super().get_route_handler()

        async def translating(request: Request) -> Response:
            try:
                return await handler(request)
            except SpeechSettingsError as error:
                raise HTTPException(status_code=error.status, detail=error.message) from error

        return translating


router = APIRouter(tags=["local"], route_class=_LocalRoute)

type _Responses = dict[int | str, dict[str, Any]]
_NOT_FOUND: _Responses = {status.HTTP_404_NOT_FOUND: {"model": ProblemDetail}}
_BUSY: _Responses = {status.HTTP_409_CONFLICT: {"model": ProblemDetail}}
_INVALID: _Responses = {
    status.HTTP_422_UNPROCESSABLE_CONTENT: {"model": ProblemDetail | ValidationProblem}
}
_NO_SPACE: _Responses = {status.HTTP_507_INSUFFICIENT_STORAGE: {"model": ProblemDetail}}


def _container(request: Request) -> Any:
    return request.app.state.container


def _system(request: Request) -> SystemService:
    service: SystemService = _container(request).system
    return service


def _setup(request: Request) -> SetupService:
    service: SetupService = _container(request).setup
    return service


def _local_models(request: Request) -> LocalModelsService:
    service: LocalModelsService = _container(request).local_models
    return service


System = Annotated[SystemService, Depends(_system)]
Setup = Annotated[SetupService, Depends(_setup)]
LocalModels = Annotated[LocalModelsService, Depends(_local_models)]


@router.get("/v1/system")
async def get_system(system: System) -> SystemReport:
    """This computer: its GPUs, memory and disk, the chat model it is fit for, and the engines."""
    return await system.report()


@router.get("/v1/setup")
async def get_setup(setup: Setup) -> SetupState:
    """What the first run still needs, and its downloads."""
    return await setup.state()


@router.post(
    "/v1/setup",
    status_code=status.HTTP_202_ACCEPTED,
    responses={**_BUSY, **_INVALID, **_NO_SPACE},
)
async def start_setup(body: SetupChoice, setup: Setup) -> SetupState:
    """Download what is missing, one model at a time, for the chat model chosen."""
    return await setup.start(body)


@router.delete("/v1/setup")
async def cancel_setup(setup: Setup) -> SetupState:
    """The learner's Cancel: the downloads stop; Start begins again."""
    return await setup.cancel()


@router.get("/v1/llm/local-models")
async def get_local_models(local_models: LocalModels) -> LocalChatModels:
    return await local_models.view()


@router.post(
    "/v1/llm/local-models/{key}/download",
    status_code=status.HTTP_202_ACCEPTED,
    responses={**_NOT_FOUND, **_BUSY, **_NO_SPACE},
)
async def download_local_model(key: str, local_models: LocalModels) -> LocalChatModels:
    return await local_models.download(key)


@router.delete(
    "/v1/llm/local-models/{key}/download",
    status_code=status.HTTP_204_NO_CONTENT,
    responses=_NOT_FOUND,
)
async def cancel_local_model_download(key: str, local_models: LocalModels) -> None:
    await local_models.cancel(key)


@router.delete(
    "/v1/llm/local-models/{key}",
    status_code=status.HTTP_204_NO_CONTENT,
    responses={**_NOT_FOUND, **_BUSY},
)
async def uninstall_local_model(key: str, local_models: LocalModels) -> None:
    """Refused (409) while a task uses it."""
    await local_models.uninstall(key)
