"""A stand-in for the api, run by `unit/test_local_processes.py` and
`engines/test_engine_lifetime.py`: it starts one engine through `SubprocessLauncher`, prints the
engine's pid, and dies abruptly when its stdin ends (or when the test kills it first). It never
stops the engine nor closes the launcher, as a crashed api would not. The engine must die with it
(spec: "A crash of the api alone kills its engines").

Usage: python lifetime_child.py <log file> [<engine argv, JSON> [<extra environment, JSON>]]

The engine is, by default, the base Python interpreter sleeping for a minute: a plain program,
as the real engines are. (On Windows a virtual environment's `python.exe` is a redirector that runs
the base interpreter as its own child, so the pid printed would not be the program's.) Its home
folder is `home` next to the log file.
"""

import asyncio
import json
import os
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path

from vt_api.adapters.local_processes import SubprocessLauncher

ENGINE = "import time; time.sleep(60)"
PYTHON: str = getattr(sys, "_base_executable", sys.executable)


async def main(log_file: Path, argv: Sequence[str], env: Mapping[str, str] | None) -> None:
    launcher = SubprocessLauncher(home=log_file.parent / "home")
    engine = await launcher.start(argv, log_file=log_file, env=env)
    print(engine.pid, flush=True)
    await asyncio.to_thread(sys.stdin.buffer.read)  # until the test closes our stdin
    os._exit(0)  # no cleanup at all: no terminate, no close(), no wait


if __name__ == "__main__":
    argv: list[str] = json.loads(sys.argv[2]) if len(sys.argv) > 2 else [PYTHON, "-c", ENGINE]
    env: dict[str, str] | None = json.loads(sys.argv[3]) if len(sys.argv) > 3 else None
    asyncio.run(main(Path(sys.argv[1]), argv, env))
