"""File logs of local mode: `api.log` in `VT_LOG_DIR`, rotated, besides uvicorn's console output."""

import copy
from pathlib import Path
from typing import Any

from uvicorn.config import LOGGING_CONFIG

from vt_api.config import LogLevel

MAX_BYTES = 5 * 1024 * 1024
BACKUPS = 3


def log_config(log_dir: Path | None, level: LogLevel) -> dict[str, Any] | None:
    """uvicorn's logging config plus a rotating `log_dir/api.log` for the root, `uvicorn` and
    `uvicorn.access` loggers. None without a folder: uvicorn's default, unchanged."""
    if log_dir is None:
        return None
    log_dir.mkdir(parents=True, exist_ok=True)
    config: dict[str, Any] = copy.deepcopy(LOGGING_CONFIG)
    config["formatters"]["file"] = {
        "format": "%(asctime)s %(levelname)s %(name)s: %(message)s",
    }
    config["handlers"]["file"] = {
        "class": "logging.handlers.RotatingFileHandler",
        "formatter": "file",
        "filename": str(log_dir / "api.log"),
        "maxBytes": MAX_BYTES,
        "backupCount": BACKUPS,
        "encoding": "utf-8",
    }
    for name in ("uvicorn", "uvicorn.access"):
        config["loggers"][name]["handlers"] = [*config["loggers"][name]["handlers"], "file"]
    config["root"] = {"handlers": ["file"], "level": level}
    return config
