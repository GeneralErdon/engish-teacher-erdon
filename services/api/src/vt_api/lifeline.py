"""The stdin lifeline of local mode: the desktop app holds the api's stdin open, and closes it to
ask the api to stop. A crash of the app closes it too, so the api never outlives the app
(spec: "The process tree")."""

import os
import sys
import threading
from collections.abc import Callable
from typing import BinaryIO

_CHUNK = 4096

FORCE_EXIT_AFTER_S = 20.0
"""After stdin ended, the api exits by itself if it is still running: past uvicorn's graceful
shutdown (12 s) and the lifespan's own shutdown. The app's 15 s kill died with the app when the
app crashed; on Linux nothing else would end an api whose shutdown hangs."""


def watch_stdin(on_end: Callable[[], None], stream: BinaryIO | None = None) -> threading.Thread:
    """Start a daemon thread that reads `stream` (the process's stdin by default) until it ends or
    fails, then calls `on_end` once. Whatever the parent writes is ignored."""

    def watch() -> None:
        try:
            if stream is not None:
                while stream.read(_CHUNK):
                    pass
            else:
                # The descriptor, not `sys.stdin.buffer`: a read waiting on the buffer holds its
                # lock, and an interpreter that exits meanwhile (a failed startup, a port taken)
                # cannot close stdin and aborts. fd 0 itself is never closed here. No stdin at all
                # (`sys.stdin` is None) means nobody holds the lifeline: stop now.
                descriptor = sys.stdin.fileno()
                while os.read(descriptor, _CHUNK):
                    pass
        except OSError, ValueError, AttributeError:
            pass  # a broken, closed or missing pipe is an end too
        on_end()

    thread = threading.Thread(target=watch, name="stdin-lifeline", daemon=True)
    thread.start()
    return thread


def force_exit_after(
    seconds: float,
    exit: Callable[[int], object] = os._exit,
) -> threading.Timer:
    """Call `exit(1)` once `seconds` have passed, from a daemon timer; `cancel()` it to stop."""
    timer = threading.Timer(seconds, exit, args=(1,))
    timer.daemon = True
    timer.start()
    return timer
