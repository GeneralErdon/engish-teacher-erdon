"""The stdin lifeline (spec: "The process tree"): in local mode the api exits when its stdin
closes, which is how Tauri asks it to stop, and how a crashed app still stops it."""

import io
import os
import sys
import threading
from collections.abc import Buffer, Iterator

import pytest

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
