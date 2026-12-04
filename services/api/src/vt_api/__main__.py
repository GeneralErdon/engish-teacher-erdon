"""Entry point (`vt-api` or `python -m vt_api`): uvicorn configured from `Settings`."""

import uvicorn
from uvicorn.config import LOGGING_CONFIG

from vt_api.config import Settings
from vt_api.lifeline import FORCE_EXIT_AFTER_S, force_exit_after, watch_stdin
from vt_api.logs import log_config

# An open conversation's note is written on shutdown: longer than the session's 10 s close grace,
# within the 15 s the desktop app waits in all.
GRACEFUL_SHUTDOWN_S = 12


def main() -> None:
    settings = Settings()
    server = uvicorn.Server(
        uvicorn.Config(
            "vt_api.main:create_app",
            factory=True,
            host=settings.host,
            port=settings.port,
            log_level=settings.log_level.lower(),
            log_config=log_config(settings.log_dir, settings.log_level) or LOGGING_CONFIG,
            server_header=False,
            timeout_graceful_shutdown=GRACEFUL_SHUTDOWN_S,
        )
    )
    if settings.local:
        # The desktop app closes our stdin to stop us, and so does its crash. A shutdown that
        # hangs then is ended anyway: no api outlives the app (on Windows its job object ends it).
        def on_end() -> None:
            server.should_exit = True
            force_exit_after(FORCE_EXIT_AFTER_S)

        watch_stdin(on_end)
    server.run()


if __name__ == "__main__":
    main()
