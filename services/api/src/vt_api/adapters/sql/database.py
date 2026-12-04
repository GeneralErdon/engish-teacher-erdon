"""The encrypted database: SQLCipher (AES-256 on every page, with the bundled OpenSSL), a file
only its owner can read, and the schema migrated at startup.

Blocking calls: the repositories run them in worker threads. A settings store sees a few
queries per minute at most, so a thread per query costs nothing and keeps one synchronous code
path for SQLite today and Postgres later.
"""

import os
import threading
from collections.abc import Iterator, Mapping
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from alembic import command
from alembic.config import Config
from sqlalchemy import (
    URL,
    Connection,
    Engine,
    create_engine,
    event,
    insert,
    make_url,
    update,
)
from sqlalchemy.exc import DatabaseError as SqlDatabaseError
from sqlalchemy.orm import Session

from vt_api.adapters.secret_box import SecretBox, derive_key
from vt_api.adapters.secret_key import MasterKey

MIGRATIONS = "vt_api.adapters.sql:migrations"


class DatabaseKeyError(Exception):
    """The database exists but this key does not open it; the message says what to do."""


@dataclass(frozen=True, slots=True)
class Database:
    engine: Engine
    secrets: SecretBox
    """Seals secret columns (API keys) on top of the file encryption."""
    lock: threading.RLock = field(default_factory=threading.RLock)
    """One database operation at a time. The sqlcipher3 driver must not share a connection
    between threads (DB-API threadsafety 1); with several worker threads checking connections
    out of the pool at once it crashed (SIGSEGV: one thread closing a connection another was
    running a statement on). A settings store sees a few queries a minute: serialising costs
    nothing."""

    @contextmanager
    def session(self) -> Iterator[Session]:
        """A `Session` for one operation, holding `lock` until it ends."""
        with self.lock, Session(self.engine) as session:
            yield session

    def close(self) -> None:
        """Dispose of the engine once the operation in progress, if any, ends. The sqlcipher
        dialect pools with `SingletonThreadPool`, whose `dispose()` closes every thread's
        connection, a statement's included: a read still running at shutdown crashed (SIGSEGV)."""
        with self.lock:
            self.engine.dispose()


def sqlite_path(url: str) -> Path:
    """The file behind a `sqlite:///` URL. Only SQLite is supported for now."""
    parsed = make_url(url)
    if parsed.get_backend_name() != "sqlite" or parsed.database in (None, "", ":memory:"):
        msg = (
            "VT_DATABASE_URL must point to a SQLite file, e.g. sqlite:///data/voice-tutor.db "
            f"(got {parsed.render_as_string()})"
        )
        raise ValueError(msg)
    return Path(parsed.database)


def open_database(url: str, master: MasterKey) -> Database:
    """Open (or create) the database and bring its schema up to date. Blocking."""
    path = sqlite_path(url)
    _create_private_file(path)
    # A raw 256-bit key (`x'...'`): SQLCipher skips its passphrase derivation.
    raw_key = derive_key(master.value, "sqlcipher").hex()
    engine = create_engine(
        URL.create("sqlite+pysqlcipher", password=f"x'{raw_key}'", database=str(path))
    )
    event.listen(engine, "connect", _configure_connection)
    event.listen(engine, "begin", _begin)
    secrets = SecretBox(derive_key(master.value, "columns"))
    try:
        migrate(engine, secrets)
    except SqlDatabaseError as error:
        engine.dispose()
        msg = (
            f"Cannot open the database {path} with the key from {master.where}: it was "
            "encrypted with another key, or it is damaged. Use the original key (VT_SECRET_KEY "
            "or VT_SECRET_KEY_FILE), or move the file away to start with empty settings."
        )
        raise DatabaseKeyError(msg) from error
    return Database(engine, secrets)


def migrate(engine: Engine, secrets: SecretBox) -> None:
    """Bring the schema up to date. `secrets` lets a migration seal API keys again when what
    they are bound to changes (0004)."""
    config = Config()
    config.set_main_option("script_location", MIGRATIONS)
    with engine.begin() as connection:
        config.attributes["connection"] = connection
        config.attributes["secrets"] = secrets
        command.upgrade(config, "head")


def _create_private_file(path: Path) -> None:
    """Mode 0600 from the start: SQLite creates its journal files with the same mode."""
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.close(os.open(path, os.O_WRONLY | os.O_CREAT, 0o600))
    path.chmod(0o600)  # an older file may have been readable by others


def _configure_connection(connection: Any, _record: object) -> None:  # DB-API connection
    # The driver's own transaction handling sends no BEGIN before DDL, so a migration's
    # DROP/CREATE would commit one by one and a failure halfway would lose data. SQLAlchemy's
    # recipe for (py)sqlite: the driver never begins on its own; `_begin` does, for every
    # transaction, so each one (DDL included) commits or rolls back as a whole. A deferred BEGIN
    # turns a transaction that reads and then writes into "database is locked" when another writer
    # commits in between (WAL), so saves write first (`write_single_row`). BEGIN IMMEDIATE would
    # avoid that too, but under concurrent requests it crashed the sqlcipher3 driver (SIGSEGV in
    # sqlite3_last_insert_rowid).
    connection.isolation_level = None
    cursor = connection.cursor()
    # A wrong key is reported once, by `open_database`, not also on stderr.
    cursor.execute("PRAGMA cipher_log_level = NONE")
    cursor.execute("PRAGMA foreign_keys = ON")
    # Deleted data (an old API key) is overwritten, not left in free pages.
    cursor.execute("PRAGMA secure_delete = ON")
    cursor.execute("PRAGMA journal_mode = WAL")
    cursor.close()


def _begin(connection: Connection) -> None:
    """Start every SQLAlchemy transaction explicitly (see `_configure_connection`)."""
    connection.exec_driver_sql("BEGIN")


def write_single_row(session: Session, row: type[Any], values: Mapping[str, object]) -> None:
    """Save the single row (`id = 1`) of a settings table, writing first: UPDATE, then INSERT if
    there was no row. A read before the write would fail at once with "database is locked" when
    another writer commits in between (see `_configure_connection`); a first write waits for it.
    """
    updated = session.connection().execute(
        update(row).where(row.__table__.c.id == 1).values(values)
    )
    if updated.rowcount == 0:
        session.connection().execute(insert(row).values({"id": 1, **values}))
