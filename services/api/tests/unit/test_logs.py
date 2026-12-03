"""File logs (spec: "Where things live", `logs/`): with `VT_LOG_DIR`, the api writes `api.log`
there, rotated, besides the console output uvicorn gives today."""

import copy
import logging
import logging.config
from collections.abc import Iterator
from logging.handlers import RotatingFileHandler
from pathlib import Path

import pytest
from uvicorn.config import LOGGING_CONFIG

from vt_api.logs import log_config

FIVE_MB = 5 * 1024 * 1024
"""The plan's "5 MB", in its own units (it counts 1.5 GB as 1536 MiB)."""


def _all_loggers() -> list[logging.Logger]:
    named = logging.Logger.manager.loggerDict.values()
    return [logging.getLogger(), *(log for log in named if isinstance(log, logging.Logger))]


def _pytests(handler: logging.Handler) -> bool:
    """pytest's own capture handlers, which it adds and removes around each test phase."""
    return type(handler).__module__.startswith("_pytest")


type LoggerState = tuple[list[logging.Handler], int, bool, bool]


@pytest.fixture
def restore_logging() -> Iterator[None]:
    """`dictConfig` changes the process's logging: put back every logger's handlers, level,
    propagation and `disabled`, and close the file handlers the test added."""
    saved: dict[str, LoggerState] = {
        log.name: (
            [h for h in log.handlers if not _pytests(h)],
            log.level,
            log.propagate,
            log.disabled,
        )
        for log in _all_loggers()
    }
    yield
    for log in _all_loggers():
        handlers, level, propagate, disabled = saved.get(
            log.name, ([], logging.NOTSET, True, False)
        )
        for handler in [h for h in log.handlers if not _pytests(h) and h not in handlers]:
            log.removeHandler(handler)
            handler.close()
        for handler in handlers:
            if handler not in log.handlers:
                log.addHandler(handler)
        log.setLevel(level)
        log.propagate = propagate
        log.disabled = disabled


def _file_handlers(log: logging.Logger) -> list[RotatingFileHandler]:
    return [h for h in log.handlers if isinstance(h, RotatingFileHandler)]


@pytest.mark.usefixtures("restore_logging")
def test_log_config_writes_api_log(tmp_path: Path) -> None:
    log_dir = tmp_path / "logs"  # missing: created
    uvicorns_own = copy.deepcopy(LOGGING_CONFIG)

    config = log_config(log_dir, "INFO")

    assert config is not None
    assert uvicorns_own == LOGGING_CONFIG  # a copy: uvicorn's default stays as it was
    logging.config.dictConfig(config)
    logging.getLogger("uvicorn.error").info("Uvicorn running on 127.0.0.1")
    logging.getLogger("uvicorn.access").info("GET /healthz 200")
    logging.getLogger("vt_api.container").info("Settings database ready")
    logging.getLogger("vt_api.container").debug("below the level")
    logging.getLogger().warning("from the root")
    for handler in _file_handlers(logging.getLogger()):
        handler.flush()

    written = (log_dir / "api.log").read_text(encoding="utf-8")
    for line in [
        "Uvicorn running on 127.0.0.1",
        "GET /healthz 200",
        "Settings database ready",
        "from the root",
    ]:
        assert written.count(line) == 1, line  # once: no logger writes it twice
    assert "below the level" not in written


@pytest.mark.usefixtures("restore_logging")
def test_log_config_rotates_api_log(tmp_path: Path) -> None:
    config = log_config(tmp_path, "INFO")
    assert config is not None

    logging.config.dictConfig(config)

    [api_log] = _file_handlers(logging.getLogger())
    assert Path(api_log.baseFilename) == tmp_path / "api.log"
    assert (api_log.maxBytes, api_log.backupCount) == (FIVE_MB, 3)
    # Paths and text may be accented (`C:\Users\José Pérez`); Windows' default is not UTF-8.
    assert api_log.encoding == "utf-8"
    # The uvicorn loggers do not propagate (uvicorn's dict config): each writes to the same file.
    for name in ["uvicorn", "uvicorn.access"]:
        assert _file_handlers(logging.getLogger(name)) == [api_log], name
    # The console output stays as uvicorn gives it today.
    assert set(LOGGING_CONFIG["handlers"]) <= set(config["handlers"])


def test_log_config_none_without_dir() -> None:
    assert log_config(None, "INFO") is None


@pytest.mark.usefixtures("restore_logging")
def test_log_config_in_a_folder_with_spaces_and_accents(tmp_path: Path) -> None:
    """Review Focus 1: the log folder is under the user's (`C:\\Users\\José Pérez\\…`), and
    lines carry such paths. Missing parents are created; the file is UTF-8 and each line names
    its level and logger (what a "failed" report points the learner to)."""
    log_dir = tmp_path / "José Pérez" / "App Data" / "voice-tutor" / "logs"
    config = log_config(log_dir, "INFO")
    assert config is not None

    logging.config.dictConfig(config)
    logging.getLogger("vt_api.engines").info("whisper-server failed in %s ✗", log_dir)
    for handler in _file_handlers(logging.getLogger()):
        handler.flush()

    [line] = [
        line
        for line in (log_dir / "api.log").read_bytes().decode("utf-8").splitlines()
        if "whisper-server failed" in line
    ]
    assert f"{log_dir} ✗" in line
    assert "INFO" in line
    assert "vt_api.engines" in line


@pytest.mark.usefixtures("restore_logging")
def test_log_config_keeps_the_loggers_created_before(tmp_path: Path) -> None:
    """The api's modules create their loggers at import, before uvicorn applies the config:
    they must not be disabled by it."""
    early = logging.getLogger("vt_api.audit.created_at_import")
    config = log_config(tmp_path, "INFO")
    assert config is not None

    logging.config.dictConfig(config)
    early.info("still heard")
    for handler in _file_handlers(logging.getLogger()):
        handler.flush()

    assert not early.disabled
    assert "still heard" in (tmp_path / "api.log").read_text(encoding="utf-8")


@pytest.mark.usefixtures("restore_logging")
def test_log_config_keeps_uvicorns_console_output(tmp_path: Path) -> None:
    """The file is added, not swapped in: uvicorn's console handlers stay on its loggers (the
    developer running the api by hand still sees them)."""
    config = log_config(tmp_path, "INFO")
    assert config is not None

    logging.config.dictConfig(config)

    for name in ["uvicorn", "uvicorn.access"]:
        console = [
            handler
            for handler in logging.getLogger(name).handlers
            if type(handler) is logging.StreamHandler
        ]
        assert len(console) == 1, name
