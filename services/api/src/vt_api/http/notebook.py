"""`/v1/notebook`: the learning folder's settings and status, and the learner's material
requests. Every answer is the whole notebook view."""

from typing import Annotated, Any

from fastapi import APIRouter, Depends, HTTPException, Request, status

from vt_api.ports.notebook import FolderUnavailableError, PathOutsideFolderError
from vt_api.services.notebook import InvalidFolderError, NotebookService, UnknownRequestError
from vt_contracts.llm import ProblemDetail, ValidationProblem
from vt_contracts.notebook import MaterialRequest, NotebookSettings, NotebookView

router = APIRouter(prefix="/v1/notebook", tags=["notebook"])


def _notebook_service(request: Request) -> NotebookService:
    service: NotebookService = request.app.state.container.notebook
    return service


Notebook = Annotated[NotebookService, Depends(_notebook_service)]

type _Responses = dict[int | str, dict[str, Any]]
_INVALID: _Responses = {
    status.HTTP_422_UNPROCESSABLE_CONTENT: {"model": ProblemDetail | ValidationProblem}
}
"""A malformed request, or a folder that cannot be used."""
_UNKNOWN: _Responses = {status.HTTP_404_NOT_FOUND: {"model": ProblemDetail}}


def _unusable(error: FolderUnavailableError | PathOutsideFolderError) -> HTTPException:
    message = error.message if isinstance(error, FolderUnavailableError) else str(error)
    return HTTPException(status.HTTP_422_UNPROCESSABLE_CONTENT, message)


@router.get("")
async def get_notebook(notebook: Notebook) -> NotebookView:
    return await notebook.view()


@router.put("", responses=_INVALID)
async def save_notebook(body: NotebookSettings, notebook: Notebook) -> NotebookView:
    try:
        return await notebook.save(body)
    except InvalidFolderError as error:
        raise HTTPException(status.HTTP_422_UNPROCESSABLE_CONTENT, error.message) from error


@router.post("/requests", status_code=status.HTTP_202_ACCEPTED, responses=_INVALID)
async def request_material(body: MaterialRequest, notebook: Notebook) -> NotebookView:
    """Queue exercises or a guide; the note-taker makes it when it is free."""
    try:
        return await notebook.request_material(body.text)
    except (FolderUnavailableError, PathOutsideFolderError) as error:
        raise _unusable(error) from error


@router.delete("/requests/{request_id}", responses={**_UNKNOWN, **_INVALID})
async def dismiss_request(request_id: str, notebook: Notebook) -> NotebookView:
    """Forget a request that failed too often."""
    try:
        return await notebook.dismiss(request_id)
    except UnknownRequestError as error:
        raise HTTPException(status.HTTP_404_NOT_FOUND, error.message) from error
    except (FolderUnavailableError, PathOutsideFolderError) as error:
        raise _unusable(error) from error
