"""`/v1/library`: the learning folder as the app shows it. Paths are relative to the folder in
use; hidden entries (`.tutor/`, `.trash/`) are never reachable."""

from typing import Annotated, Any

from fastapi import APIRouter, Depends, HTTPException, Query, Request, status
from fastapi.responses import JSONResponse

from vt_api.domain.library.paths import LibraryPathError
from vt_api.ports.notebook import FolderUnavailableError, PathOutsideFolderError
from vt_api.services.library import (
    LibraryConflictError,
    LibraryExistsError,
    LibraryNotFoundError,
    LibraryProtectedError,
    LibraryService,
)
from vt_contracts.library import (
    CheckRequest,
    Dashboard,
    FileWrite,
    LibraryConflict,
    LibraryFile,
    LibraryTree,
    MoveRequest,
    MoveResult,
    NewFolder,
    SearchResults,
    TrashResult,
)
from vt_contracts.llm import ProblemDetail, ValidationProblem

router = APIRouter(prefix="/v1/library", tags=["library"])


def _library_service(request: Request) -> LibraryService:
    service: LibraryService = request.app.state.container.library
    return service


Library = Annotated[LibraryService, Depends(_library_service)]

type _Responses = dict[int | str, dict[str, Any]]
_INVALID: _Responses = {
    status.HTTP_422_UNPROCESSABLE_CONTENT: {"model": ProblemDetail | ValidationProblem}
}
"""A malformed request, a path the library refuses, or a folder that cannot be used."""
_MISSING: _Responses = {status.HTTP_404_NOT_FOUND: {"model": ProblemDetail}}
_TAKEN: _Responses = {status.HTTP_409_CONFLICT: {"model": ProblemDetail}}
"""Something is already there, or the note-taker keeps the entry where it is."""


def _refused(error: Exception) -> HTTPException:
    """The library's and the folder's refusals, as the status each one means."""
    match error:
        case LibraryNotFoundError():
            return HTTPException(status.HTTP_404_NOT_FOUND, error.message)
        case LibraryExistsError() | LibraryProtectedError():
            return HTTPException(status.HTTP_409_CONFLICT, error.message)
        case LibraryPathError() | FolderUnavailableError():
            return HTTPException(status.HTTP_422_UNPROCESSABLE_CONTENT, error.message)
        case _:
            return HTTPException(status.HTTP_422_UNPROCESSABLE_CONTENT, str(error))


_REFUSALS = (
    LibraryNotFoundError,
    LibraryExistsError,
    LibraryProtectedError,
    LibraryPathError,
    FolderUnavailableError,
    PathOutsideFolderError,
)


@router.get("/tree", responses=_INVALID)
async def get_tree(library: Library) -> LibraryTree:
    """Every folder and note, as a flat list."""
    try:
        return await library.tree()
    except _REFUSALS as error:
        raise _refused(error) from error


@router.get("/file", responses={**_MISSING, **_INVALID})
async def get_file(path: Annotated[str, Query()], library: Library) -> LibraryFile:
    try:
        return await library.file(path)
    except _REFUSALS as error:
        raise _refused(error) from error


@router.put(
    "/file",
    responses={status.HTTP_409_CONFLICT: {"model": LibraryConflict}, **_INVALID},
    response_model=LibraryFile,
)
async def put_file(body: FileWrite, library: Library) -> LibraryFile | JSONResponse:
    """Write a note over the version it was based on (`version: null` creates it). When the
    note changed meanwhile, nothing is written and the 409 carries it as it is now."""
    try:
        return await library.write(body)
    except LibraryConflictError as conflict:
        return JSONResponse(
            LibraryConflict(current=conflict.current).model_dump(mode="json"),
            status_code=status.HTTP_409_CONFLICT,
        )
    except _REFUSALS as error:
        raise _refused(error) from error


@router.post("/folders", status_code=status.HTTP_201_CREATED, responses={**_TAKEN, **_INVALID})
async def post_folder(body: NewFolder, library: Library) -> None:
    try:
        await library.make_folder(body.path)
    except _REFUSALS as error:
        raise _refused(error) from error


@router.post("/move", responses={**_MISSING, **_TAKEN, **_INVALID})
async def post_move(body: MoveRequest, library: Library) -> MoveResult:
    """Rename a note or a folder within its folder."""
    try:
        return await library.move(body)
    except _REFUSALS as error:
        raise _refused(error) from error


@router.delete("/entries", responses={**_MISSING, **_TAKEN, **_INVALID})
async def delete_entry(path: Annotated[str, Query()], library: Library) -> TrashResult:
    """Move a note or a folder to `.trash/` in the learning folder."""
    try:
        return await library.delete(path)
    except _REFUSALS as error:
        raise _refused(error) from error


@router.get("/search", responses=_INVALID)
async def get_search(q: Annotated[str, Query()], library: Library) -> SearchResults:
    try:
        return await library.search(q)
    except _REFUSALS as error:
        raise _refused(error) from error


@router.get("/dashboard", responses=_INVALID)
async def get_dashboard(library: Library) -> Dashboard:
    """The progress panel's figures, computed from the folder."""
    try:
        return await library.dashboard()
    except _REFUSALS as error:
        raise _refused(error) from error


@router.post("/check", status_code=status.HTTP_202_ACCEPTED, responses={**_MISSING, **_INVALID})
async def post_check(body: CheckRequest, library: Library) -> LibraryFile:
    """Grade the exact answers now; the Notes model judges the rest when it is free."""
    try:
        return await library.check(body.path)
    except _REFUSALS as error:
        raise _refused(error) from error
