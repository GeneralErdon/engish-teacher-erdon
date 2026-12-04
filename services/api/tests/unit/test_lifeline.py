"""The stdin lifeline (spec: "The process tree"): in local mode the api exits when its stdin
closes, which is how Tauri asks it to stop, and how a crashed app still stops it. If the graceful
shutdown that follows hangs, a timer forces the exit: the app that would have killed the api may
have died with its own 15 s wait (final review)."""

import inspect
import io
import os
import sys
import threading
import time
from collections.abc import Buffer, Iterator
from pathlib import Path

import pytest

from vt_api import lifeline
from vt_api.lifeline import watch_stdin

WITHIN_S = 2.0


class Ends:
    """An `on_end` that counts its calls."""

    def __init__(self) -> None:
        self.calls = 0
        self.called = threading.Event()

    def __call__(self) -> None:
        self.calls += 1
        self.called.set()


class Pipe:
    """A pipe as the api's stdin sees it: `reader` is the api's side, the write end the
    parent's (Tauri's)."""

    def __init__(self) -> None:
        read_fd, self._write_fd = os.pipe()
        self.reader = os.fdopen(read_fd, "rb")
        self._writing = True

    def write(self, data: bytes) -> None:
        os.write(self._write_fd, data)

    def close_write(self) -> None:
        """The parent closes its end (or dies): the reader gets end-of-file."""
        if self._writing:
            self._writing = False
            os.close(self._write_fd)

    def close(self) -> None:
        self.close_write()  # first, so a watcher blocked on read ends
        self.reader.close()


@pytest.fixture
def pipe() -> Iterator[Pipe]:
    pipe = Pipe()
    yield pipe
    pipe.close()


def _ended(thread: threading.Thread, ends: Ends) -> None:
    assert ends.called.wait(WITHIN_S), "on_end was not called"
    thread.join(WITHIN_S)
    assert not thread.is_alive()
    assert ends.calls == 1


def test_watch_stdin_calls_back_once_on_eof(pipe: Pipe) -> None:
    ends = Ends()

    thread = watch_stdin(ends, pipe.reader)

    assert thread.daemon  # never keeps the process alive by itself
    assert thread.is_alive()
    # Whatever the parent writes is not an end; only end-of-file is.
    pipe.write(b"anything\n")
    assert not ends.called.wait(0.2)
    assert ends.calls == 0

    pipe.close_write()

    _ended(thread, ends)


class _Broken(io.RawIOBase):
    """A stream whose every read fails, as a closed or invalid stdin can."""

    def __init__(self, error: Exception) -> None:
        self._error = error

    def readable(self) -> bool:
        return True

    def readinto(self, buffer: Buffer, /) -> int:
        raise self._error


@pytest.mark.parametrize(
    "error",
    [
        pytest.param(OSError(9, "Bad file descriptor"), id="OSError"),
        pytest.param(ValueError("I/O operation on closed file"), id="ValueError"),
    ],
)
def test_watch_stdin_calls_back_on_a_read_error(error: Exception) -> None:
    """A stdin that cannot be read can never deliver the end-of-file: stop now, rather than
    run on with no way to be stopped. The error is handled in the thread, not raised there
    (pytest would report an unhandled thread exception)."""
    ends = Ends()

    with io.BufferedReader(_Broken(error)) as stream:
        thread = watch_stdin(ends, stream)

        _ended(thread, ends)


def test_watch_stdin_calls_back_on_a_closed_stream(pipe: Pipe) -> None:
    pipe.reader.close()  # reading it raises ValueError
    ends = Ends()

    thread = watch_stdin(ends, pipe.reader)

    _ended(thread, ends)


def test_watch_stdin_reads_the_process_stdin_by_default(
    monkeypatch: pytest.MonkeyPatch, pipe: Pipe
) -> None:
    stdin = io.TextIOWrapper(pipe.reader)
    monkeypatch.setattr(sys, "stdin", stdin)
    ends = Ends()

    thread = watch_stdin(ends)

    assert not ends.called.wait(0.2)
    pipe.close_write()
    _ended(thread, ends)
    stdin.detach()  # the fixture closes the reader


def test_watch_stdin_calls_back_when_there_is_no_stdin(monkeypatch: pytest.MonkeyPatch) -> None:
    """Python sets `sys.stdin` to None when the process starts without one (its descriptor
    closed, or no handle on Windows). There is then no end-of-file to wait for: stop now, as
    for a read error. Running on would leave the desktop app no graceful way to stop the api,
    and its open conversation's note would be lost when the app kills it."""
    monkeypatch.setattr(sys, "stdin", None)
    ends = Ends()

    thread = watch_stdin(ends)

    _ended(thread, ends)


def _process_stdin(fd: int) -> io.TextIOWrapper:
    """`sys.stdin` as Python builds it on `fd`: text over a buffered reader, which never closes
    the descriptor itself."""
    return io.TextIOWrapper(open(fd, "rb", closefd=False))


def test_the_process_stdin_closes_while_the_watcher_waits(
    monkeypatch: pytest.MonkeyPatch, pipe: Pipe
) -> None:
    """The interpreter closes `sys.stdin` when the process exits, and the api exits for reasons
    of its own (a failed startup, a port taken) while the app holds its stdin open. A watcher that
    waits in `sys.stdin.buffer.read` holds the stream's lock meanwhile: closing it then waits for
    the read, and at the exit the interpreter gives up after a second and aborts (`Fatal Python
    error: _enter_buffered_busy`). The maintainer's AppImage dumped core on each failed start."""
    stdin = _process_stdin(pipe.reader.fileno())
    monkeypatch.setattr(sys, "stdin", stdin)
    ends = Ends()
    thread = watch_stdin(ends)
    assert not ends.called.wait(0.2)  # waiting in its read

    closing = threading.Thread(target=stdin.close, daemon=True)
    closing.start()
    closing.join(WITHIN_S)
    closed_at_once = not closing.is_alive()
    pipe.close_write()  # ends the watcher's read: a close still waiting on it goes on too

    _ended(thread, ends)
    closing.join(WITHIN_S)
    assert not closing.is_alive()
    assert closed_at_once, "closing sys.stdin waited for the watcher's read"


@pytest.mark.parametrize("unusable", ["closed", "write-only"])
def test_watch_stdin_calls_back_when_the_process_stdin_cannot_be_read(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, unusable: str
) -> None:
    """The process's own stdin, closed or on a descriptor that cannot be read, can never deliver
    the end-of-file, as for a stream passed in: stop now."""
    stdin = (tmp_path / "stdin").open("w", encoding="utf-8")
    if unusable == "closed":
        stdin.close()
    monkeypatch.setattr(sys, "stdin", stdin)
    ends = Ends()

    try:
        thread = watch_stdin(ends)

        _ended(thread, ends)
    finally:
        stdin.close()


# ---------------------------------------------------------------- the forced exit


class Exits:
    """An `exit` that records its status codes, in place of `os._exit`."""

    def __init__(self) -> None:
        self.codes: list[int] = []
        self.called = threading.Event()

    def __call__(self, code: int) -> None:
        self.codes.append(code)
        self.called.set()


FORCE_S = 0.3
"""A short delay for the tests: the real one is `FORCE_EXIT_AFTER_S`."""


def test_force_exit_after_exits_with_1_once_the_delay_has_passed() -> None:
    exits = Exits()
    started = time.monotonic()

    timer = lifeline.force_exit_after(FORCE_S, exit=exits)

    assert isinstance(timer, threading.Timer)
    assert timer.daemon  # never keeps the process alive by itself: a clean exit needs no cancel
    assert not exits.called.wait(FORCE_S / 3)  # not before the delay
    assert exits.called.wait(WITHIN_S), "exit was never called"
    assert time.monotonic() - started >= FORCE_S * 0.9
    assert exits.codes == [1]  # once, and not a clean exit
    timer.join(WITHIN_S)
    assert not timer.is_alive()


def test_a_cancelled_forced_exit_never_happens() -> None:
    """A shutdown that ends in time cancels it."""
    exits = Exits()
    timer = lifeline.force_exit_after(FORCE_S, exit=exits)

    timer.cancel()

    assert not exits.called.wait(FORCE_S * 2)
    timer.join(WITHIN_S)
    assert not timer.is_alive()
    assert exits.codes == []


def test_the_forced_exit_is_os_exit_after_twenty_seconds() -> None:
    """`os._exit`: no `atexit` handler, no thread join, nothing that a hung shutdown could hold
    up. Twenty seconds: after uvicorn's 12 s graceful shutdown and the lifespan's end
    (`test_entrypoint.py` checks the order)."""
    assert lifeline.FORCE_EXIT_AFTER_S == 20.0
    exit_parameter = inspect.signature(lifeline.force_exit_after).parameters["exit"]
    assert exit_parameter.default is os._exit
