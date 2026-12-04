"""The real entry point (`python -m vt_api`: settings, uvicorn, the stdin lifeline, file logs) on
a stand-in app, for the process tests in `test_lifeline_process.py`.

The app is the real `create_app` (so its middleware) over a fake container, with two stand-ins
whose work a graceful shutdown must let finish:
- its lifespan, standing for the container's (which closes the database, and stops the engines);
- `/test/conversation`, a socket that writes its "note" a while after the client goes, as an
  open conversation does when the api stops.

Each step is appended to the file named by the first argument.

With a second argument, a number of seconds, the lifespan's shutdown never ends (uvicorn gives it
no timeout), and the forced exit that the lifeline arms comes after that many seconds instead of
its real twenty; the delay it was armed with is recorded.

Usage: python local_api.py <record file> [<forced exit's delay, s>]
"""

import os
import sys
import threading
from collections.abc import AsyncIterator, Callable
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import create_autospec

import anyio
from fastapi import FastAPI, WebSocket, WebSocketDisconnect

import vt_api.main
from vt_api import __main__ as entrypoint
from vt_api import lifeline
from vt_api.config import Settings
from vt_api.container import Container

NOTE_WRITING_S = 1.0
"""Well within the graceful shutdown's 10 s."""
FORCE_S: float | None = float(sys.argv[2]) if len(sys.argv) > 2 else None
"""The forced exit's delay in place of the real one; the shutdown hangs. None: as the api is."""

_real_create_app = vt_api.main.create_app


def record(step: str) -> None:
    with Path(sys.argv[1]).open("a", encoding="utf-8") as file:
        file.write(step + "\n")


def _hasten_the_forced_exit(seconds: float) -> None:
    """Arm the real forced exit, after `seconds`, wherever the entry point looks it up."""
    real = getattr(lifeline, "force_exit_after", None)
    if real is None:  # an api that forces nothing: the shutdown hangs for good
        return

    def force_exit_after(
        armed_with: float, exit: Callable[[int], object] = os._exit
    ) -> threading.Timer:
        record(f"forced exit armed: {armed_with:g} s")
        timer: threading.Timer = real(seconds, exit)
        return timer

    for module in (lifeline, entrypoint):  # the entry point may hold the name itself
        setattr(module, "force_exit_after", force_exit_after)  # noqa: B010 (absent until then)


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
        if FORCE_S is not None:
            await anyio.sleep_forever()  # a shutdown that never ends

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
    if FORCE_S is not None:
        _hasten_the_forced_exit(FORCE_S)
    entrypoint.main()
    record("exited")
