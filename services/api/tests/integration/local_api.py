"""The real entry point (`python -m vt_api`: settings, uvicorn, the stdin lifeline, file logs) on
a stand-in app, for the process tests in `test_lifeline_process.py`.

The app is the real `create_app` (so its middleware) over a fake container, with two stand-ins
whose work a graceful shutdown must let finish:
- its lifespan, standing for the container's (which closes the database, and stops the engines);
- `/test/conversation`, a socket that writes its "note" a while after the client goes, as an
  open conversation does when the api stops.

Each step is appended to the file named by the first argument.
Usage: python local_api.py <record file>
"""

import sys
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import create_autospec

import anyio
from fastapi import FastAPI, WebSocket, WebSocketDisconnect

import vt_api.main
from vt_api import __main__ as entrypoint
from vt_api.config import Settings
from vt_api.container import Container

NOTE_WRITING_S = 1.0
"""Well within the graceful shutdown's 10 s."""

_real_create_app = vt_api.main.create_app


def record(step: str) -> None:
    with Path(sys.argv[1]).open("a", encoding="utf-8") as file:
        file.write(step + "\n")


def create_app(
    settings: Settings | None = None,
    container: Container | None = None,
    *,
    local_routes: bool | None = None,
) -> FastAPI:
    app = _real_create_app(
        settings,
        container or create_autospec(Container, instance=True),
        local_routes=local_routes,
    )

    @asynccontextmanager
    async def lifespan(_: FastAPI) -> AsyncIterator[None]:
        record("started")
        yield
        record("lifespan shutdown")

    app.router.lifespan_context = lifespan

    @app.websocket("/test/conversation")
    async def conversation(websocket: WebSocket) -> None:
        await websocket.accept()
        await websocket.send_text("ready")
        try:
            while True:
                await websocket.receive_text()
        except WebSocketDisconnect:
            pass
        await anyio.sleep(NOTE_WRITING_S)
        record("note written")

    return app


if __name__ == "__main__":
    vt_api.main.create_app = create_app  # uvicorn imports "vt_api.main:create_app"
    entrypoint.main()
    record("exited")
