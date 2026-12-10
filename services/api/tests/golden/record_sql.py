"""Record `sql.json`: the Python api's settings database, for `services/api/tests/sql_storage.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_sql.py

The Python api encrypted the whole file with SQLCipher. The Rust api keeps its schema and its
rows, not that encryption, so everything here is recorded on plain SQLite: the Alembic migrations
run on a `sqlite:///` engine (`migrate`), and the repositories write through a `Database` built
on that engine.

The sections:
- `sqlite_path`: `VT_DATABASE_URL` values with the file `sqlite_path` gives (`str` of the
  `Path`), or what it raises: the exception's name and message. `ArgumentError` is SQLAlchemy
  failing to parse the URL at all, and a `ValueError` that is not `sqlite_path`'s own is
  `int()` refusing the port; Rust returns the same messages.
- `key_context`: what a sealed API key is bound to, for a few providers.
- `schema`: the five tables at revision 0005, `alembic_version` left out. For each table: its
  `PRAGMA table_list` entry (type, ncol, wr, strict), its `PRAGMA table_info` rows, its named
  constraints, its `PRAGMA index_list` (name, unique, origin, partial) and its
  `PRAGMA foreign_key_list`. A named constraint is read from the `CREATE TABLE` text in
  `sqlite_master`: `CONSTRAINT <name> <kind> (<body>)`, kept as the name, the kind in capitals
  and the parenthesised body without whitespace. `objects`: every other schema object (the
  indexes SQLite makes for primary keys) as type, name and table.
- `rows`: settings saved by `SqlLlmConfigRepository` and `SqlLearnerProfileRepository`, with the
  rows they leave in each table. Each row is a list of `[column, typeof, value]` in the table's
  column order: blobs in hex, and `updated_at` by its type only (its value is the time of the
  save). Sealing takes a random nonce: here `os.urandom` hands out the nonces of a fixed
  sequence, so every run writes the same file. The API keys are structured, not random, and the
  fields avoid credential-like names, so gitleaks has nothing to flag.
"""

import asyncio
import hashlib
import json
import os
import sqlite3
import tempfile
from contextlib import closing
from pathlib import Path
from typing import Any
from unittest import mock

from pydantic import SecretStr
from sqlalchemy import create_engine

from vt_api.adapters.secret_box import SecretBox, derive_key
from vt_api.adapters.sql.database import Database, migrate, sqlite_path
from vt_api.adapters.sql.learner_profile import SqlLearnerProfileRepository
from vt_api.adapters.sql.llm_config import SqlLlmConfigRepository, key_context
from vt_api.domain.llm import RegisteredProvider, SavedLlmSettings, TaskAssignment
from vt_contracts.learner import CefrLevel, ExplanationLanguage, LearnerProfile
from vt_contracts.llm import LlmTask, ProviderKind

OUTPUT = Path(__file__).with_name("sql.json")

TABLES = ["learner_profile", "llm_providers", "llm_tasks", "notebook_settings", "speech_settings"]

# (name, url)
URLS: list[tuple[str, str]] = [
    ("relative", "sqlite:///data/x.db"),
    ("the default of a source checkout", "sqlite:///data/voice-tutor.db"),
    ("absolute", "sqlite:////abs/x.db"),
    ("the Docker default", "sqlite:////data/voice-tutor.db"),
    ("absolute, with spaces and accents", "sqlite:////home/usuario/Inglés/voice tutor.db"),
    ("relative, with spaces and accents", "sqlite:///mi carpeta/configuración ñ.db"),
    ("an emoji", "sqlite:///data/🔑.db"),
    ("a bare percent sign", "sqlite:///data/100%.db"),
    ("a percent-encoded percent sign", "sqlite:///data/100%25.db"),
    ("a percent-encoded space", "sqlite:///data/a%20b.db"),
    ("a percent sign that encodes nothing", "sqlite:///data/%zz.db"),
    ("percent-encoded UTF-8", "sqlite:///data/ingl%C3%A9s.db"),
    ("a query string", "sqlite:///data/x.db?mode=ro"),
    ("a hash", "sqlite:///data/x.db#frag"),
    ("an at sign in the path", "sqlite:///data/a@b.db"),
    ("a trailing space", "sqlite:///x.db "),
    ("a leading dot folder", "sqlite:///./x.db"),
    ("a parent folder", "sqlite:///../x.db"),
    ("a doubled slash inside", "sqlite:///data//x.db"),
    ("an absolute file named :memory:", "sqlite:////:memory:"),
    ("the SQLCipher driver", "sqlite+pysqlcipher:///x.db"),
    ("the pysqlite driver", "sqlite+pysqlite:///x.db"),
    ("a host, ignored", "sqlite://host/x.db"),
    ("no database", "sqlite://"),
    ("an empty database", "sqlite:///"),
    ("in memory", "sqlite:///:memory:"),
    ("in memory, with a query string", "sqlite:///:memory:?cache=shared"),
    ("Postgres", "postgresql://db/voice"),
    ("Postgres with a password, hidden", "postgresql://vt:pw@db/voice"),
    ("Postgres with a port, accents and a query", "postgresql://vt@db:5432/voix é?b=2 3&a=1"),
    ("Postgres on IPv6", "postgresql://[::1]:5432/voice"),
    ("MySQL", "mysql:///x"),
    ("SQLite in capitals", "SQLITE:///x.db"),
    ("a file URL", "file:///x.db"),
    # How SQLAlchemy's pattern backtracks over the user, the host and the port.
    ("a password up to the first at sign", "postgresql://a:b@c@d/x"),
    ("an at sign in the username", "postgresql://a@b@c/x"),
    ("a colon in the password", "postgresql://a:b:c@d/x"),
    ("an empty password, hidden", "postgresql://u:@db/x"),
    ("an empty username", "postgresql://@db/x"),
    ("a percent-encoded at sign in the username", "postgresql://u%40x:p@db/x"),
    ("a percent-encoded space in the username", "postgresql://u%20x@db/x"),
    ("a non-ASCII username", "postgresql://ü@db/x"),
    ("IPv6 without its closing bracket", "postgresql://[::1/x"),
    ("empty brackets", "postgresql://[]/x"),
    ("a bracket inside brackets", "postgresql://[a]b]/x"),
    ("IPv6 with a zone", "postgresql://[fe80::1%25eth0]:5432/x"),
    ("IPv6 followed by text", "postgresql://[::1]x/db"),
    ("every part at once", "postgresql://a:b@[::1]:5/x?k=v"),
    ("a port that is not a number", "postgresql://db:abc/x"),
    ("an empty port", "postgresql://db:/x"),
    ("a port with a plus sign", "postgresql://db:+5432/x"),
    ("a port with a leading zero", "postgresql://db:05432/x"),
    ("a negative port", "postgresql://db:-1/x"),
    ("a port with an underscore", "postgresql://db:1_000/x"),
    ("a port after a space", "postgresql://db: 5/x"),
    ("a port beyond 64 bits", "postgresql://db:99999999999999999999/x"),
    ("repeated query keys and a plus sign", "postgresql://db/x?b=2&a=1&b=1+2&c=%2B"),
    ("a query value with a bad escape", "postgresql://db/x?a=%zz"),
    ("a semicolon in the query", "postgresql://db/x?a=1;b=2"),
    ("an empty query key", "postgresql://db/x?=1"),
    ("an empty query value", "postgresql://db/x?a="),
    ("an empty query", "postgresql://db/x?"),
    ("a query without a database", "postgresql://db?x=1"),
    ("a newline in the query", "postgresql://db/x?a=1\nb=2"),
    ("a non-ASCII database and query", "postgresql://db/é?ü=ö"),
    ("a percent-encoded question mark and ampersand", "postgresql://db/%3F?q=%26"),
    ("a query key without a value", "sqlite:///x.db?a"),
    ("a newline in a SQLite query", "sqlite:///x.db?a=1\nb=2"),
    ("a percent-encoded plus sign", "sqlite:///%2B.db"),
    ("a percent-encoded :memory:", "sqlite:///%3Amemory%3A"),
    (":MEMORY: in capitals, a file", "sqlite:///:MEMORY:"),
    ("a newline in the path", "sqlite:///x\n.db"),
    ("a trailing newline", "sqlite:///x.db\n"),
    ("a truncated UTF-8 escape", "sqlite:///data/%E2%82.db"),
    ("a UTF-8 lead byte before an accent", "sqlite:///data/%C3é.db"),
    ("a host and a port, ignored", "sqlite://host:1/x.db"),
    ("a user and a password, ignored", "sqlite://u:p@/x.db"),
    ("a non-ASCII drivername", "pöstgres://db/x"),
    ("SQLite with a non-ASCII letter", "sqlïte:///x.db"),
    ("a drivername with digits and an underscore", "my_db2+drv://h/x"),
    ("not a URL", "not a url"),
    ("empty", ""),
    ("only the scheme", "sqlite:"),
    ("one slash", "sqlite:/x.db"),
    ("no scheme", "://x"),
    ("a leading space", " sqlite:///x.db"),
]

# (provider id, base URL)
CONTEXTS: list[tuple[str, str]] = [
    ("bb" * 16, "http://proxy.example:8080/v1"),
    ("aa" * 16, "https://api.anthropic.com"),
    ("aa" * 16, "https://api.anthropic.com/"),
    ("environment", ""),
    ("", ""),
    ("a|b", "https://llm.example/ñandú/🔑?x=1"),
]

MASTER = bytes(range(32))

FIRST_ID = "bb" * 16
SECOND_ID = "aa" * 16
THIRD_ID = "cc" * 16
FOURTH_ID = "dd" * 16

# (id, name, kind, base URL, API key): in creation order, which is not the order of the ids.
PROVIDERS: list[tuple[str, str, ProviderKind, str, str]] = [
    (FIRST_ID, "Work proxy", "openai_compatible", "http://proxy.example:8080/v1", ""),
    (SECOND_ID, "Anthropic", "anthropic", "https://api.anthropic.com", "sk-test-0000-0000"),
    (THIRD_ID, "Ollama en casa ñ", "ollama", "http://localhost:11434", ""),
    (FOURTH_ID, "Clé 🔑 OpenAI", "openai", "https://api.openai.com/v1", "sk-test-1111-ñ"),
]

# (task, provider id, model)
TASKS: list[tuple[LlmTask, str, str]] = [
    ("conversation", SECOND_ID, "claude-sonnet-4-5"),
    ("corrections", FIRST_ID, "gemma-3-4b-it-q4"),
    ("notes", "environment", "gemma-3-12b-it"),
    ("material", FOURTH_ID, "gpt-5-mini"),
]

# Saved one after the other: the last one is what the table holds.
PROFILES: list[tuple[CefrLevel, ExplanationLanguage]] = [("A2", "english"), ("C1", "native")]


class Nonces:
    """`os.urandom` for `SecretBox.seal`: the nonces of a fixed sequence."""

    def __init__(self) -> None:
        self.handed: list[bytes] = []

    def __call__(self, size: int) -> bytes:
        assert size == 12, f"a {size}-byte nonce"
        nonce = hashlib.sha256(f"sql.json nonce {len(self.handed) + 1}".encode()).digest()[:size]
        self.handed.append(nonce)
        return nonce


def _sqlite_paths() -> list[dict[str, str]]:
    cases = []
    for name, url in URLS:
        case = {"name": name, "url": url}
        try:
            case["path"] = str(sqlite_path(url))
        except Exception as error:  # recorded: Rust gives the same message
            case["exception"] = type(error).__name__
            case["error"] = str(error)
        cases.append(case)
    return cases


def _closing(text: str, opening: int) -> int:
    """Where the parenthesis at `opening` closes."""
    depth = 0
    for at in range(opening, len(text)):
        depth += {"(": 1, ")": -1}.get(text[at], 0)
        if depth == 0:
            return at
    raise AssertionError(f"unbalanced parentheses in {text!r}")


def _constraints(sql: str) -> list[list[str]]:
    """Each `CONSTRAINT <name> <kind> (<body>)` of a `CREATE TABLE`: the name, the kind in
    capitals with single spaces, and the body from its parenthesis to the matching one, without
    whitespace."""
    found = []
    upper = sql.upper()
    start = upper.find("CONSTRAINT")
    while start != -1:
        rest = sql[start + len("CONSTRAINT") :]
        opening = rest.index("(")
        name, kind = rest[:opening].split(maxsplit=1)
        body = "".join(rest[opening : _closing(rest, opening) + 1].split())
        found.append([name, " ".join(kind.upper().split()), body])
        start = upper.find("CONSTRAINT", start + len("CONSTRAINT"))
    return found


def _schema(connection: sqlite3.Connection) -> dict[str, Any]:
    names = sorted(
        name
        for (name,) in connection.execute(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name != 'alembic_version'"
        )
    )
    assert names == TABLES, names
    tables: dict[str, Any] = {}
    for table in TABLES:
        [listed] = connection.execute(
            "SELECT type, ncol, wr, strict FROM pragma_table_list WHERE name = ?", (table,)
        ).fetchall()
        [(sql,)] = connection.execute(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?", (table,)
        ).fetchall()
        tables[table] = {
            "table_list": list(listed),
            "table_info": [list(row) for row in connection.execute(f"PRAGMA table_info({table})")],
            "constraints": _constraints(sql),
            "index_list": sorted(
                [name, unique, origin, partial]
                for _seq, name, unique, origin, partial in connection.execute(
                    f"PRAGMA index_list({table})"
                )
            ),
            "foreign_key_list": [
                list(row) for row in connection.execute(f"PRAGMA foreign_key_list({table})")
            ],
        }
    objects = sorted(
        list(row)
        for row in connection.execute(
            "SELECT type, name, tbl_name FROM sqlite_master "
            "WHERE type != 'table' AND tbl_name != 'alembic_version'"
        )
    )
    return {"tables": tables, "objects": objects}


def _cell(column: str, value: object) -> list[object]:
    """`[column, typeof, value]` as SQLite stores it."""
    match value:
        case None:
            stored: list[object] = ["null", None]
        case bool():
            raise AssertionError(f"{column}: sqlite3 never returns a bool")
        case int():
            stored = ["integer", value]
        case float():
            stored = ["real", value]
        case str():
            stored = ["text", value]
        case bytes():
            stored = ["blob", value.hex()]
        case _:
            raise AssertionError(f"{column}: {value!r}")
    if column == "updated_at":
        stored[1] = None
    return [column, *stored]


def _rows(connection: sqlite3.Connection, table: str, order_by: str) -> list[list[list[object]]]:
    cursor = connection.execute(f"SELECT * FROM {table} ORDER BY {order_by}")  # noqa: S608
    columns = [description[0] for description in cursor.description]
    return [
        [_cell(column, value) for column, value in zip(columns, row, strict=True)] for row in cursor
    ]


def _settings() -> SavedLlmSettings:
    return SavedLlmSettings(
        providers=tuple(
            RegisteredProvider(provider_id, name, kind, base_url, SecretStr(plaintext))
            for provider_id, name, kind, base_url, plaintext in PROVIDERS
        ),
        tasks={task: TaskAssignment(provider_id, model) for task, provider_id, model in TASKS},
    )


def _saved(database: Database, nonces: Nonces) -> None:
    async def save() -> None:
        llm = SqlLlmConfigRepository(database)
        learner = SqlLearnerProfileRepository(database)
        with mock.patch.object(os, "urandom", nonces):
            await llm.save(_settings())
        assert await llm.load() == _settings()
        for level, explanations in PROFILES:
            await learner.save(LearnerProfile(level=level, explanations=explanations))

    asyncio.run(save())


def _record_schema() -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "voice-tutor.db"
        engine = create_engine(f"sqlite:///{path}")
        try:
            migrate(engine, SecretBox(bytes(32)))
        finally:
            engine.dispose()
        with closing(sqlite3.connect(path)) as connection:
            return _schema(connection)


def _record_rows() -> dict[str, Any]:
    nonces = Nonces()
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "voice-tutor.db"
        engine = create_engine(f"sqlite:///{path}")
        box = SecretBox(derive_key(MASTER, "columns"))
        database = Database(engine, box)
        try:
            migrate(engine, box)
            _saved(database, nonces)
        finally:
            database.close()
        with closing(sqlite3.connect(path)) as connection:
            tables = {
                "llm_providers": _rows(connection, "llm_providers", "position"),
                "llm_tasks": _rows(connection, "llm_tasks", "task"),
                "learner_profile": _rows(connection, "learner_profile", "id"),
            }
    sealed = [
        bytes.fromhex(str(value))
        for cells in tables["llm_providers"]
        for column, _type, value in cells
        if column == "api_key" and value is not None
    ]
    assert len(sealed) == len([plaintext for *_, plaintext in PROVIDERS if plaintext])
    assert [value[1:13] for value in sealed] == nonces.handed, "one nonce per key, in order"
    level, explanations = PROFILES[-1]
    return {
        "master_hex": MASTER.hex(),
        "providers": [
            {
                "id": provider_id,
                "name": name,
                "kind": kind,
                "base_url": base_url,
                "plaintext": plaintext,
                "context": key_context(provider_id, base_url),
            }
            for provider_id, name, kind, base_url, plaintext in PROVIDERS
        ],
        "tasks": [
            {"task": task, "provider_id": provider_id, "model": model}
            for task, provider_id, model in TASKS
        ],
        "learner": {"level": level, "explanations": explanations},
        "tables": tables,
    }


def record() -> None:
    golden = {
        "sqlite_path": _sqlite_paths(),
        "key_context": [
            {
                "provider_id": provider_id,
                "base_url": base_url,
                "context": key_context(provider_id, base_url),
            }
            for provider_id, base_url in CONTEXTS
        ],
        "schema": _record_schema(),
        "rows": _record_rows(),
    }
    names = [name for name, _ in URLS]
    assert len(set(names)) == len(names), "duplicate case names"
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(
        f"{len(URLS)} URLs, {len(CONTEXTS)} contexts, {len(TABLES)} tables, "
        f"{len(PROVIDERS)} providers"
    )


if __name__ == "__main__":
    record()
