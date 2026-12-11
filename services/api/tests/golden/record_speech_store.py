"""Record `speech_store.json`: how the Python api's `SqlSpeechSettingsRepository` writes and reads
the speech settings row, for `services/api/tests/speech_store.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_speech_store.py

As `record_sql.py` does, everything runs on plain SQLite: the Alembic migrations on a
`sqlite:///` engine, and the repository on a `Database` built on it.

The sections:
- `saves`: settings saved one after the other, and `row`, the single row they leave: a list of
  `[column, typeof, value]` in the table's column order, `updated_at` by its type only.
- `stored`: what the repository loads once one column of a saved row is changed past it. The
  first settings of `saves` are saved, then `UPDATE speech_settings SET <column> = ?` binds
  `value`, and `stored` is the `[typeof, value]` SQLite keeps after the column's affinity.
  `loaded` is the settings `load()` returns, or `null`: pydantic refused the row, which the
  repository logs as a warning (checked here: a warning exactly when `loaded` is `null`).
  The values aim at pydantic's lax mode on what the driver hands it: bytes read as their UTF-8
  text in a `str`, `int` or `float` field (never in the `Literal`), numbers with `_` between
  digits, Unicode white space around them, digits of other scripts, and floats out of range
  (`1_1` is 11.0, `inf`, `1e20`).
- `undecodable`: columns given text that is not UTF-8 (`CAST(x'ff31' AS TEXT)`). Python's driver
  raises as it reads the row, so `load()` raises instead of returning `None`, and logs no
  warning; the next save repairs the row (checked here).

Values are `{"integer": n}`, `{"real": repr}`, `{"text": s}` or `{"blob": hex}`. Settings are
written field by field, with `tts_speed` as its `repr`, so floats keep their bits.
"""

import asyncio
import json
import logging
import sqlite3
import tempfile
from contextlib import closing
from pathlib import Path
from typing import Any

from sqlalchemy import create_engine
from sqlalchemy.exc import OperationalError

from vt_api.adapters.secret_box import SecretBox
from vt_api.adapters.sql.database import Database, migrate
from vt_api.adapters.sql.speech_settings import SqlSpeechSettingsRepository
from vt_api.domain.speech import DEFAULT_GPU_MODEL
from vt_contracts.speech import SpeechSettings

OUTPUT = Path(__file__).with_name("speech_store.json")

LOGGER = "vt_api.adapters.sql.speech_settings"

BASE: dict[str, Any] = {
    "stt_model": "Systran/faster-distil-whisper-small.en",
    "stt_engine": "openai",
    "stt_gpu_model": DEFAULT_GPU_MODEL,
    "tts_model": "speaches-ai/Kokoro-82M-v1.0-ONNX",
    "tts_voice": "af_heart",
    "tts_speed": 0.95,
    "max_turn_s": 120,
}

# Saved in order: the last one is what the row holds.
SAVES: list[dict[str, Any]] = [
    BASE,
    BASE | {"tts_voice": "am_adam", "tts_speed": 1.1, "max_turn_s": 300},
    BASE
    | {
        "stt_engine": "whispercpp",
        "stt_gpu_model": "ggerganov/whisper.cpp/ggml-medium.en-q5_0.bin",
        "tts_model": "speaches-ai/piper-en_GB-alan-medium",
        "tts_voice": "en_GB-alan-medium",
        "tts_speed": 0.7,
        "max_turn_s": 30,
    },
]

E_WITH_ACUTE = chr(0x00E9)
U_WITH_DIAERESIS = chr(0x00FC)
NO_BREAK_SPACE = chr(0x00A0)
EM_SPACE = chr(0x2003)
IDEOGRAPHIC_SPACE = chr(0x3000)
ARABIC_INDIC_120 = "".join(chr(0x0660 + digit) for digit in (1, 2, 0))
FULLWIDTH_120 = "".join(chr(0xFF10 + digit) for digit in (1, 2, 0))
FULLWIDTH_1_1 = f"{chr(0xFF11)}.{chr(0xFF11)}"
BYTE_ORDER_MARK = chr(0xFEFF)

# (column, value bound to the UPDATE)
CHANGES: list[tuple[str, object]] = [
    ("max_turn_s", 5),
    ("max_turn_s", 29),
    ("max_turn_s", 30),
    ("max_turn_s", 300),
    ("max_turn_s", 301),
    ("max_turn_s", 0),
    ("max_turn_s", -120),
    ("max_turn_s", 2**63 - 1),
    ("max_turn_s", 120.5),
    ("max_turn_s", 120.0),
    ("max_turn_s", 1e300),
    ("max_turn_s", "120"),
    ("max_turn_s", " 120 "),
    ("max_turn_s", "120.0"),
    ("max_turn_s", "120.5"),
    ("max_turn_s", "+120"),
    ("max_turn_s", "1_20"),
    ("max_turn_s", "0x78"),
    ("max_turn_s", "abc"),
    ("max_turn_s", ""),
    ("max_turn_s", b"120"),
    ("max_turn_s", b"abc"),
    ("max_turn_s", b"\xff"),
    ("tts_speed", 0.7),
    ("tts_speed", 1.3),
    ("tts_speed", 0.6999999999999998),
    ("tts_speed", 1.3000000000000003),
    ("tts_speed", 2.0),
    ("tts_speed", -1.0),
    ("tts_speed", 1),
    ("tts_speed", 0),
    ("tts_speed", "1.1"),
    ("tts_speed", " 1.1 "),
    ("tts_speed", "1_1"),
    ("tts_speed", "fast"),
    ("tts_speed", "nan"),
    ("tts_speed", "inf"),
    ("tts_speed", ""),
    ("tts_speed", b"1.1"),
    ("tts_speed", b"fast"),
    ("stt_engine", "whispercpp"),
    ("stt_engine", "gpu"),
    ("stt_engine", "OpenAI"),
    ("stt_engine", "openai "),
    ("stt_engine", ""),
    ("stt_engine", 1),
    ("stt_engine", b"openai"),
    ("stt_engine", b"whispercpp"),
    ("stt_model", ""),
    ("stt_model", 42),
    ("stt_model", 1.5),
    ("stt_model", f"acm{E_WITH_ACUTE}/m{U_WITH_DIAERESIS}del"),
    ("stt_model", b"Systran/faster-whisper-small.en"),
    ("stt_model", b"\xff\xfe"),
    ("stt_gpu_model", ""),
    ("stt_gpu_model", b"ggerganov/whisper.cpp/ggml-base.en.bin"),
    ("tts_model", b"\x00"),
    ("tts_voice", ""),
    ("tts_voice", 1.5),
    # Bytes, as pydantic reads them in a number field.
    ("max_turn_s", b" 120 "),
    ("max_turn_s", b"+120"),
    ("max_turn_s", b"1_20"),
    ("max_turn_s", b"120.0"),
    ("max_turn_s", b"120.5"),
    ("max_turn_s", b"0120"),
    ("max_turn_s", b"120\n"),
    ("max_turn_s", b"1e2"),
    ("max_turn_s", ARABIC_INDIC_120.encode()),
    ("tts_speed", b" 1.1 "),
    ("tts_speed", b"1_0"),
    ("tts_speed", b"0.9_5"),
    ("tts_speed", b"1."),
    ("tts_speed", b".9"),
    ("tts_speed", b"1e0"),
    ("tts_speed", b"+1.1"),
    ("tts_speed", b"1"),
    ("tts_speed", (BYTE_ORDER_MARK + "1.1").encode()),
    # Text that SQLite keeps as text, as pydantic reads it in a number field.
    ("max_turn_s", "1_20 "),
    ("max_turn_s", " +1_20 "),
    ("max_turn_s", "12_0"),
    ("max_turn_s", "1_2_0"),
    ("max_turn_s", "_120"),
    ("max_turn_s", "120_"),
    ("max_turn_s", "1__20"),
    ("max_turn_s", NO_BREAK_SPACE + "120"),
    ("max_turn_s", EM_SPACE + "120"),
    ("max_turn_s", "120" + IDEOGRAPHIC_SPACE),
    ("max_turn_s", ARABIC_INDIC_120),
    ("max_turn_s", FULLWIDTH_120),
    ("max_turn_s", "120.00000000000001"),
    ("max_turn_s", 1e20),
    ("max_turn_s", float("inf")),
    ("tts_speed", "0.9_5"),
    ("tts_speed", "1.1_0"),
    ("tts_speed", "1_0e-1"),
    ("tts_speed", "1_0.5"),
    ("tts_speed", NO_BREAK_SPACE + "1.1"),
    ("tts_speed", "1.1" + IDEOGRAPHIC_SPACE),
    ("tts_speed", FULLWIDTH_1_1),
    ("tts_speed", "1.0 x"),
    ("tts_speed", "0x1p0"),
    ("tts_speed", "Infinity"),
    ("tts_speed", float("inf")),
    # Text in the text fields: kept as it is.
    ("stt_model", " Systran/faster-whisper-small.en "),
    ("tts_voice", " af_heart\n"),
    ("stt_gpu_model", "\t"),
    ("stt_engine", " openai"),
    ("stt_engine", "openai\x00"),
    ("stt_model", (BYTE_ORDER_MARK + "Systran/x").encode()),
    ("stt_model", b"\xed\xa0\x80"),  # a surrogate, which UTF-8 forbids
    ("tts_voice", b"af\x00heart"),
]

UNDECODABLE_COLUMNS = [
    "stt_model",
    "stt_engine",
    "stt_gpu_model",
    "tts_model",
    "tts_voice",
    "tts_speed",
    "max_turn_s",
]


class Warnings(logging.Handler):
    def __init__(self) -> None:
        super().__init__(logging.WARNING)
        self.messages: list[str] = []

    def emit(self, record: logging.LogRecord) -> None:
        self.messages.append(record.getMessage())


def _value(value: object) -> dict[str, Any]:
    match value:
        case bool():
            raise AssertionError(f"a bool: {value!r}")
        case int():
            return {"integer": value}
        case float():
            return {"real": repr(value)}
        case str():
            return {"text": value}
        case bytes():
            return {"blob": value.hex()}
        case _:
            raise AssertionError(repr(value))


def _settings(settings: SpeechSettings | None) -> dict[str, Any] | None:
    if settings is None:
        return None
    dumped = settings.model_dump()
    dumped["tts_speed"] = repr(dumped["tts_speed"])
    return dumped


def _cell(column: str, value: object) -> list[object]:
    """`[column, typeof, value]` as SQLite stores it."""
    match value:
        case int():
            stored: list[object] = ["integer", value]
        case float():
            stored = ["real", repr(value)]
        case str():
            stored = ["text", value]
        case _:
            raise AssertionError(f"{column}: {value!r}")
    if column == "updated_at":
        stored[1] = None
    return [column, *stored]


class Store:
    """A migrated database in `folder`, its repository, and a warning handler."""

    def __init__(self, path: Path) -> None:
        self.path = path
        engine = create_engine(f"sqlite:///{path}")
        self.database = Database(engine, SecretBox(bytes(32)))
        migrate(engine, self.database.secrets)
        self.repository = SqlSpeechSettingsRepository(self.database)

    def close(self) -> None:
        self.database.close()


async def _saves(folder: Path) -> list[list[object]]:
    store = Store(folder / "saves.db")
    try:
        assert await store.repository.load() is None
        for values in SAVES:
            await store.repository.save(SpeechSettings.model_validate(values))
        assert await store.repository.load() == SpeechSettings.model_validate(SAVES[-1])
    finally:
        store.close()
    with closing(sqlite3.connect(folder / "saves.db")) as connection:
        cursor = connection.execute("SELECT * FROM speech_settings ORDER BY id")
        columns = [description[0] for description in cursor.description]
        [row] = cursor.fetchall()
    return [_cell(column, value) for column, value in zip(columns, row, strict=True)]


async def _stored(folder: Path, number: int, column: str, value: object) -> dict[str, Any]:
    path = folder / f"stored-{number}.db"
    store = Store(path)
    warnings = Warnings()
    logger = logging.getLogger(LOGGER)
    try:
        await store.repository.save(SpeechSettings.model_validate(SAVES[0]))
        with closing(sqlite3.connect(path)) as connection:
            connection.execute(f"UPDATE speech_settings SET {column} = ?", (value,))  # noqa: S608
            connection.commit()
            [(kind, kept)] = connection.execute(
                f"SELECT typeof({column}), {column} FROM speech_settings"  # noqa: S608
            ).fetchall()
        logger.addHandler(warnings)
        try:
            loaded = await store.repository.load()
        finally:
            logger.removeHandler(warnings)
    finally:
        store.close()
    assert (loaded is None) == bool(warnings.messages), (column, value, warnings.messages)
    assert all("unreadable saved speech settings" in m for m in warnings.messages)
    return {
        "column": column,
        "value": _value(value),
        "stored": [kind, _value(kept)[kind] if kind != "null" else None],
        "loaded": _settings(loaded),
    }


async def _undecodable(folder: Path, column: str) -> dict[str, Any]:
    path = folder / f"undecodable-{column}.db"
    store = Store(path)
    warnings = Warnings()
    logger = logging.getLogger(LOGGER)
    first = SpeechSettings.model_validate(SAVES[0])
    try:
        await store.repository.save(first)
        with closing(sqlite3.connect(path)) as connection:
            connection.execute(
                f"UPDATE speech_settings SET {column} = CAST(x'ff31' AS TEXT)"  # noqa: S608
            )
            connection.commit()
            [(kind,)] = connection.execute(
                f"SELECT typeof({column}) FROM speech_settings"  # noqa: S608
            ).fetchall()
        assert kind == "text", (column, kind)
        logger.addHandler(warnings)
        try:
            await store.repository.load()
        except OperationalError as error:
            raised = type(error.orig).__name__
        else:
            raise AssertionError(f"{column}: the load did not raise")
        finally:
            logger.removeHandler(warnings)
        assert warnings.messages == [], (column, warnings.messages)
        await store.repository.save(first)
        assert await store.repository.load() == first, column
    finally:
        store.close()
    return {"column": column, "raised": raised}


async def _record() -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as name:
        folder = Path(name)
        row = await _saves(folder)
        stored = [
            await _stored(folder, number, column, value)
            for number, (column, value) in enumerate(CHANGES)
        ]
        undecodable = [await _undecodable(folder, column) for column in UNDECODABLE_COLUMNS]
    return {
        "saves": [_settings(SpeechSettings.model_validate(values)) for values in SAVES],
        "row": row,
        "stored": stored,
        "undecodable": undecodable,
    }


def record() -> None:
    changes = [(column, _value(value)) for column, value in CHANGES]
    duplicates = [change for change in changes if changes.count(change) > 1]
    assert not duplicates, f"duplicate changes {duplicates}"
    golden = asyncio.run(_record())
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    refused = sum(case["loaded"] is None for case in golden["stored"])
    print(f"{len(SAVES)} saves, {len(CHANGES)} changed rows ({refused} refused)")


if __name__ == "__main__":
    record()
