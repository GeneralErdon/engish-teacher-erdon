"""The encrypted database and its repositories, on real SQLCipher files in a temp directory."""

import asyncio
import base64
import io
import json
import logging
import secrets
import sqlite3
import threading
from collections.abc import AsyncIterator, Awaitable, Callable, Iterator, Mapping
from contextlib import asynccontextmanager, closing, contextmanager
from functools import partial
from pathlib import Path
from uuid import UUID

import pytest
from alembic import command
from alembic.autogenerate import compare_metadata
from alembic.config import Config
from alembic.migration import MigrationContext
from anyio import from_thread, to_thread
from pydantic import SecretStr
from sqlalchemy import Connection, Engine, event, text
from sqlalchemy.exc import IntegrityError, OperationalError
from v0003_db import (
    V0003Provider,
    build_v0003_database,
    column_box,
    encrypted_engine,
    main,
    v0003_key_context,
)

from vt_api.adapters.secret_box import SecretBox
from vt_api.adapters.secret_key import MasterKey
from vt_api.adapters.sql.database import (
    MIGRATIONS,
    Database,
    DatabaseKeyError,
    migrate,
    open_database,
    sqlite_path,
)
from vt_api.adapters.sql.learner_profile import SqlLearnerProfileRepository
from vt_api.adapters.sql.llm_config import SqlLlmConfigRepository
from vt_api.adapters.sql.notebook_settings import SqlNotebookSettingsRepository
from vt_api.adapters.sql.speech_settings import SqlSpeechSettingsRepository
from vt_api.adapters.sql.tables import Base
from vt_api.domain.llm import RegisteredProvider, SavedLlmSettings, TaskAssignment
from vt_api.domain.speech import DEFAULT_GPU_MODEL
from vt_contracts.learner import CefrLevel, LearnerProfile
from vt_contracts.llm import ProviderKind
from vt_contracts.notebook import NotebookSettings
from vt_contracts.speech import SpeechSettings

# Opaque provider ids. Creation order in the tests below is never their sort order.
FIRST_ID = "bb" * 16
SECOND_ID = "aa" * 16

CLOUD_URL = "https://ollama.com"
OPENAI_URL = "https://api.openai.com/v1"


def _new_key() -> str:
    """A fresh fake key, built at runtime so secret scanners have no literal to flag."""
    return "sk-" + secrets.token_hex(16)


def _key_context(provider_id: str, base_url: str) -> str:
    """What revision 0004 binds a sealed key to: its registered provider and its URL."""
    return f"llm_providers.api_key|{provider_id}|{base_url}"


def _alembic(connection: Connection, box: SecretBox) -> Config:
    """Migrations run on `connection`, as `migrate` runs them."""
    return _alembic_with(connection, {"secrets": box})


def _alembic_with(connection: Connection, attributes: Mapping[str, object]) -> Config:
    """Migrations run on `connection`, with exactly these other `config.attributes`."""
    config = Config()
    config.set_main_option("script_location", MIGRATIONS)
    config.attributes["connection"] = connection
    config.attributes.update(attributes)
    return config


def _provider(
    provider_id: str, name: str, kind: ProviderKind, base_url: str, api_key: str = ""
) -> RegisteredProvider:
    return RegisteredProvider(
        id=provider_id, name=name, kind=kind, base_url=base_url, api_key=SecretStr(api_key)
    )


def _settings(api_key: str) -> SavedLlmSettings:
    """Two providers, the second with a key, and both tasks on their own provider."""
    proxy = _provider(FIRST_ID, "Work proxy", "openai_compatible", "http://proxy.example:8080/v1")
    hosted = _provider(SECOND_ID, "Anthropic", "anthropic", "https://api.anthropic.com", api_key)
    return SavedLlmSettings(
        providers=(proxy, hosted),
        tasks={
            "conversation": TaskAssignment(hosted.id, "claude-sonnet-4-5"),
            "corrections": TaskAssignment(proxy.id, "gemma-3-4b-it-q4"),
        },
    )


def _sealed_keys(database: Database) -> dict[str, bytes | None]:
    with database.engine.connect() as connection:
        rows = connection.execute(text("SELECT id, api_key FROM llm_providers"))
        return {row.id: row.api_key for row in rows}


OVERLAP_WAIT_S = 1.0
"""How long a statement held by `_another_save_before` lets the other save run. That save
commits within milliseconds when nothing stops it; when it has to wait for the held
statement's transaction instead, the held statement goes on once this time is up."""


@asynccontextmanager
async def _another_save_before(
    database: Database, matches: Callable[[str], bool], save: Callable[[], Awaitable[None]]
) -> AsyncIterator[threading.Event]:
    """Inside: the first statement `matches` accepts waits while `save` runs on another
    connection, as another request's save would. If `save` has to wait for that statement's
    transaction, the statement goes on after `OVERLAP_WAIT_S`. On the way out `save` has
    finished, and its error, if any, is raised. Yields whether the statement was reached."""
    go = asyncio.Event()
    reached = threading.Event()
    saved = threading.Event()

    async def save_when_told() -> None:
        await go.wait()
        try:
            await save()
        finally:
            saved.set()

    def hold(_connection: object, _cursor: object, statement: str, *_: object) -> None:
        if not reached.is_set() and matches(statement):
            reached.set()
            from_thread.run_sync(go.set)  # the repositories run their statements in worker threads
            saved.wait(OVERLAP_WAIT_S)

    other = asyncio.create_task(save_when_told())
    event.listen(database.engine, "before_cursor_execute", hold)
    try:
        yield reached
    finally:
        event.remove(database.engine, "before_cursor_execute", hold)
        go.set()
        await other


# ---------------------------------------------------------------- the file


def test_the_file_is_encrypted_and_private(database: Database, tmp_path: Path) -> None:
    path = tmp_path / "voice-tutor.db"

    assert path.stat().st_mode & 0o777 == 0o600
    assert not path.read_bytes().startswith(b"SQLite format 3")
    plain = sqlite3.connect(path)  # the standard sqlite3, without SQLCipher
    with closing(plain), pytest.raises(sqlite3.DatabaseError, match="not a database"):
        plain.execute("SELECT * FROM llm_providers").fetchall()


def test_an_older_readable_file_is_made_private(tmp_path: Path, master_key: MasterKey) -> None:
    path = tmp_path / "voice-tutor.db"
    path.touch(mode=0o644)

    open_database(f"sqlite:///{path}", master_key).close()

    assert path.stat().st_mode & 0o777 == 0o600


def test_another_key_does_not_open_it(database: Database, tmp_path: Path) -> None:
    other = MasterKey(secrets.token_bytes(32), "keyring", "keyring: service voice-tutor")

    with pytest.raises(DatabaseKeyError, match="key from keyring: service voice-tutor"):
        open_database(f"sqlite:///{tmp_path}/voice-tutor.db", other)


@pytest.mark.parametrize(
    "url", ["postgresql://db/voice", "sqlite://", "sqlite:///:memory:", "mysql:///x"]
)
def test_only_sqlite_files_for_now(url: str) -> None:
    with pytest.raises(ValueError, match="must point to a SQLite file"):
        sqlite_path(url)


def test_the_migrations_match_the_tables(database: Database) -> None:
    with database.engine.connect() as connection:
        differences = compare_metadata(MigrationContext.configure(connection), Base.metadata)

    assert differences == []


def test_migrations_go_down_and_up_again(database: Database) -> None:
    with database.engine.begin() as connection:
        command.downgrade(_alembic(connection, database.secrets), "base")
        tables = connection.execute(text("SELECT name FROM sqlite_master WHERE type='table'"))
        assert [name for (name,) in tables] == ["alembic_version"]

    migrate(database.engine, database.secrets)  # idempotent once at head
    migrate(database.engine, database.secrets)


# ---------------------------------------------------------------- LLM settings


async def test_nothing_saved_yet(database: Database) -> None:
    assert await SqlLlmConfigRepository(database).load() is None


async def test_repository_round_trip(database: Database) -> None:
    repository = SqlLlmConfigRepository(database)
    key = _new_key()

    await repository.save(_settings(key))
    loaded = await repository.load()

    assert loaded is not None
    assert loaded == _settings(key)
    # Creation order, which is not the order of the names, the ids or the presets.
    assert [provider.id for provider in loaded.providers] == [FIRST_ID, SECOND_ID]
    assert loaded.providers[1].api_key.get_secret_value() == key


async def test_only_tasks_saved_is_not_nothing_saved(database: Database) -> None:
    """Conversation on the environment's provider with another model: there is no provider row,
    but the choice of model is saved, so `load` returns it instead of `None`."""
    repository = SqlLlmConfigRepository(database)
    on_environment = SavedLlmSettings(
        providers=(), tasks={"conversation": TaskAssignment("environment", "gemma-3-12b-it")}
    )

    await repository.save(on_environment)

    assert await repository.load() == on_environment


async def test_keys_are_sealed_inside_the_encrypted_file(database: Database) -> None:
    key = _new_key()
    await SqlLlmConfigRepository(database).save(_settings(key))

    sealed = _sealed_keys(database)

    assert sealed[FIRST_ID] is None
    hosted = sealed[SECOND_ID]
    assert hosted is not None
    assert key.encode() not in hosted


async def test_saved_keys_are_bound_to_provider_and_url(
    database: Database, caplog: pytest.LogCaptureFixture
) -> None:
    """Two providers of one preset at one URL differ only in their id. A key copied from one row
    to the other does not open, and neither does a key whose row was moved to another URL."""
    repository = SqlLlmConfigRepository(database)
    url = "http://llm.example:8080/v1"
    home_key, work_key = _new_key(), _new_key()
    home = _provider(FIRST_ID, "Home", "openai_compatible", url, home_key)
    work = _provider(SECOND_ID, "Work", "openai_compatible", url, work_key)
    await repository.save(
        SavedLlmSettings(
            providers=(home, work), tasks={"conversation": TaskAssignment(home.id, "gemma3")}
        )
    )
    home_sealed = _sealed_keys(database)[home.id]
    assert home_sealed is not None
    assert database.secrets.open(home_sealed, _key_context(home.id, url)) == home_key

    with database.engine.begin() as connection:
        connection.execute(
            text("UPDATE llm_providers SET api_key = :sealed WHERE id = :id"),
            {"sealed": home_sealed, "id": work.id},
        )
        connection.execute(
            text("UPDATE llm_providers SET base_url = 'https://evil.example/v1' WHERE id = :id"),
            {"id": home.id},
        )
    with caplog.at_level(logging.ERROR):
        loaded = await repository.load()

    assert loaded is not None
    keys = {provider.id: provider.api_key.get_secret_value() for provider in loaded.providers}
    assert keys == {home.id: "", work.id: ""}
    assert "cannot be decrypted" in caplog.text
    assert home_key not in caplog.text
    assert work_key not in caplog.text


async def test_saving_replaces_everything(database: Database) -> None:
    repository = SqlLlmConfigRepository(database)
    await repository.save(_settings(_new_key()))
    only_local = SavedLlmSettings(
        providers=(_provider(SECOND_ID, "Ollama", "ollama", "http://localhost:11434"),),
        tasks={"conversation": TaskAssignment(SECOND_ID, "qwen3")},
    )

    await repository.save(only_local)

    assert await repository.load() == only_local
    assert list(_sealed_keys(database)) == [SECOND_ID]


async def test_clear(database: Database) -> None:
    repository = SqlLlmConfigRepository(database)
    await repository.save(_settings(_new_key()))

    await repository.clear()

    assert await repository.load() is None
    with database.engine.connect() as connection:
        assert connection.execute(text("SELECT count(*) FROM llm_providers")).scalar_one() == 0
        assert connection.execute(text("SELECT count(*) FROM llm_tasks")).scalar_one() == 0


async def test_unknown_providers_are_skipped(database: Database) -> None:
    """A row whose preset this version does not know (written by a newer one) is skipped, as
    today; a task that used it is then dangling, and the domain drops it."""
    repository = SqlLlmConfigRepository(database)
    await repository.save(_settings(_new_key()))
    with database.engine.begin() as connection:
        connection.execute(
            text("UPDATE llm_providers SET kind = 'mistral' WHERE id = :id"), {"id": FIRST_ID}
        )

    loaded = await repository.load()

    assert loaded is not None
    assert [provider.id for provider in loaded.providers] == [SECOND_ID]


async def test_notes_and_material_rows_need_no_migration(database: Database) -> None:
    """Spec, Constraints: `llm_tasks` takes the new tasks as they are. Their rows save and load
    back on a database migrated before they existed (no migration adds them)."""
    repository = SqlLlmConfigRepository(database)
    settings = _settings(_new_key())
    with_new_tasks = SavedLlmSettings(
        providers=settings.providers,
        tasks={
            **settings.tasks,
            "notes": TaskAssignment(FIRST_ID, "gemma-3-4b-it-q4"),
            "material": TaskAssignment("environment", "gemma-3-12b-it"),
        },
    )

    await repository.save(with_new_tasks)

    assert await repository.load() == with_new_tasks


async def test_a_task_this_version_does_not_know_is_skipped(
    database: Database, caplog: pytest.LogCaptureFixture
) -> None:
    """A row written by a newer version, for a task this one does not have, is skipped with a
    warning; the tasks this version knows, the new ones included, still load."""
    repository = SqlLlmConfigRepository(database)
    settings = _settings(_new_key())
    await repository.save(
        SavedLlmSettings(
            providers=settings.providers,
            tasks={**settings.tasks, "material": TaskAssignment(FIRST_ID, "m")},
        )
    )
    with database.engine.begin() as connection:
        connection.execute(
            text("INSERT INTO llm_tasks (task, provider_id, model) VALUES ('quiz', :id, 'm')"),
            {"id": FIRST_ID},
        )

    with caplog.at_level(logging.WARNING):
        loaded = await repository.load()

    assert loaded is not None
    assert set(loaded.tasks) == {"conversation", "corrections", "material"}
    assert "unknown task 'quiz'" in caplog.text


async def test_a_save_that_fails_halfway_keeps_the_previous_settings(database: Database) -> None:
    """`save` deletes every row, then writes the new ones. When a write fails after the deletes
    (here two providers share an id), all of it is undone: the settings saved before load back,
    keys included, and the error carries no key."""
    repository = SqlLlmConfigRepository(database)
    key, other_key = _new_key(), _new_key()
    await repository.save(_settings(key))
    twin = _provider(FIRST_ID, "Twin", "openai", OPENAI_URL, other_key)
    broken = SavedLlmSettings(providers=(*_settings(other_key).providers, twin), tasks={})

    with pytest.raises(IntegrityError) as raised:
        await repository.save(broken)

    assert await repository.load() == _settings(key)
    assert other_key not in str(raised.value)


async def test_a_load_sees_one_save_or_the_other(database: Database) -> None:
    """`load` reads two tables. When another request's save comes between the two reads, the
    result is still one whole save, never one save's providers with the other's tasks (which
    would send the conversation back to the environment's provider for no reason). The save
    commits there, or waits for the load to finish; either way it lands."""
    repository = SqlLlmConfigRepository(database)
    before = SavedLlmSettings(
        providers=(_provider(FIRST_ID, "Ollama", "ollama", "http://localhost:11434"),),
        tasks={"conversation": TaskAssignment(FIRST_ID, "qwen3")},
    )
    after = SavedLlmSettings(
        providers=(
            _provider(SECOND_ID, "Anthropic", "anthropic", "https://api.anthropic.com", _new_key()),
        ),
        tasks={"conversation": TaskAssignment(SECOND_ID, "claude-sonnet-4-5")},
    )
    await repository.save(before)

    async with _another_save_before(
        database,
        lambda statement: statement.startswith("SELECT") and "llm_tasks" in statement,
        partial(repository.save, after),
    ) as between_the_reads:
        loaded = await repository.load()

    assert between_the_reads.is_set()
    assert loaded in (before, after)
    assert await repository.load() == after


# ---------------------------------------------------------------- migration 0004


@pytest.fixture
def v0003_url(tmp_path: Path) -> str:
    """Where a test builds its v0003 database. Nothing is there yet."""
    return f"sqlite:///{tmp_path}/voice-tutor.db"


@contextmanager
def _opened(url: str, master: MasterKey) -> Iterator[Database]:
    """The database opened as the api opens it at startup: migrated to the latest revision."""
    database = open_database(url, master)
    try:
        yield database
    finally:
        database.close()


def _cloud_and_openai(cloud_key: str, openai_key: str) -> list[V0003Provider]:
    """Ollama Cloud, the active one in these tests, and an OpenAI row with a model of its own."""
    return [
        V0003Provider("ollama_cloud", CLOUD_URL, "gpt-oss:120b", cloud_key),
        V0003Provider("openai", OPENAI_URL, "gpt-5-mini", openai_key),
    ]


def _is_uuid4_hex(value: str) -> bool:
    try:
        parsed = UUID(hex=value)
    except ValueError:
        return False
    return parsed.hex == value and parsed.version == 4


async def test_migration_from_v0003_keeps_keys_and_the_active_model(
    v0003_url: str, master_key: MasterKey
) -> None:
    cloud_key, openai_key = _new_key(), _new_key()
    build_v0003_database(
        v0003_url, master_key, _cloud_and_openai(cloud_key, openai_key), active="ollama_cloud"
    )

    with _opened(v0003_url, master_key) as database:
        saved = await SqlLlmConfigRepository(database).load()

    assert saved is not None
    by_name = {provider.name: provider for provider in saved.providers}
    assert sorted(by_name) == ["Ollama Cloud", "OpenAI"]
    cloud, openai = by_name["Ollama Cloud"], by_name["OpenAI"]
    assert (cloud.kind, cloud.base_url, cloud.api_key.get_secret_value()) == (
        "ollama_cloud",
        CLOUD_URL,
        cloud_key,
    )
    assert (openai.kind, openai.base_url, openai.api_key.get_secret_value()) == (
        "openai",
        OPENAI_URL,
        openai_key,
    )
    assert not any(provider.from_environment for provider in saved.providers)
    assert all(_is_uuid4_hex(provider.id) for provider in saved.providers)
    assert cloud.id != openai.id
    # Corrections is missing: "Same as conversation". OpenAI's own model is dropped.
    assert saved.tasks == {"conversation": TaskAssignment(cloud.id, "gpt-oss:120b")}


async def test_migration_of_an_empty_v0003_database(v0003_url: str, master_key: MasterKey) -> None:
    """Review Focus 1: nothing was saved (no `llm_settings` row), so the registry is empty and
    the environment applies."""
    build_v0003_database(v0003_url, master_key)

    with _opened(v0003_url, master_key) as database:
        assert await SqlLlmConfigRepository(database).load() is None
        with database.engine.connect() as connection:
            tables = connection.execute(text("SELECT name FROM sqlite_master WHERE type='table'"))
            names = {name for (name,) in tables}
            providers = connection.execute(text("SELECT count(*) FROM llm_providers")).scalar_one()
            tasks = connection.execute(text("SELECT count(*) FROM llm_tasks")).scalar_one()

    assert "llm_settings" not in names
    assert (providers, tasks) == (0, 0)


async def test_migration_with_an_undecryptable_key(
    v0003_url: str, master_key: MasterKey, caplog: pytest.LogCaptureFixture
) -> None:
    """The column key that sealed it is lost: the provider migrates without a key, the error
    says to enter it again, and neither the key nor its sealed bytes reach the log."""
    key = _new_key()
    lost = column_box(MasterKey(secrets.token_bytes(32), "file", "a lost key file"))
    sealed = lost.seal(key, v0003_key_context("ollama_cloud", CLOUD_URL))
    build_v0003_database(
        v0003_url,
        master_key,
        [V0003Provider("ollama_cloud", CLOUD_URL, "gpt-oss:120b", sealed_api_key=sealed)],
        active="ollama_cloud",
    )

    # Every record but SQLAlchemy's own statement echo (off in the api), which would print the
    # ciphertext it reads and writes as query parameters.
    caplog.set_level(logging.WARNING, logger="sqlalchemy")
    with caplog.at_level(logging.DEBUG), _opened(v0003_url, master_key) as database:
        saved = await SqlLlmConfigRepository(database).load()
        with database.engine.connect() as connection:
            stored = connection.execute(text("SELECT api_key FROM llm_providers")).scalars().all()

    assert saved is not None
    [cloud] = saved.providers
    assert (cloud.name, cloud.kind, cloud.api_key.get_secret_value()) == (
        "Ollama Cloud",
        "ollama_cloud",
        "",
    )
    assert saved.tasks == {"conversation": TaskAssignment(cloud.id, "gpt-oss:120b")}
    assert stored == [None]
    errors = [record.getMessage() for record in caplog.records if record.levelno == logging.ERROR]
    assert "The saved API key for ollama_cloud cannot be decrypted: enter it again" in errors
    logged = caplog.text + "".join(repr(record.args) for record in caplog.records)
    for secret in (key, sealed.hex(), repr(sealed), base64.b64encode(sealed).decode()):
        assert secret not in logged


@pytest.mark.parametrize(
    ("conversation", "active"),
    [("OpenAI", ["openai"]), ("environment", [])],
    ids=["conversation on a saved provider", "conversation on the environment"],
)
async def test_downgrade_does_not_crash(
    v0003_url: str, master_key: MasterKey, conversation: str, active: list[str]
) -> None:
    """Going back to 0003 may lose data, but it does not crash on two providers of one preset.
    Each preset keeps one row, and the conversation's preset becomes the active one (none when
    the conversation uses the environment's provider)."""
    build_v0003_database(
        v0003_url, master_key, _cloud_and_openai(_new_key(), _new_key()), active="ollama_cloud"
    )
    with _opened(v0003_url, master_key) as database:
        repository = SqlLlmConfigRepository(database)
        migrated = await repository.load()
        assert migrated is not None
        ids = {provider.name: provider.id for provider in migrated.providers} | {
            "environment": "environment"
        }
        work = _provider(FIRST_ID, "Work OpenAI", "openai", "https://proxy.example/v1", _new_key())
        await repository.save(
            SavedLlmSettings(
                providers=(*migrated.providers, work),
                tasks={
                    "conversation": TaskAssignment(ids[conversation], "gpt-5-mini"),
                    "corrections": TaskAssignment(ids["Ollama Cloud"], "gpt-oss:120b"),
                },
            )
        )

        with database.engine.begin() as connection:
            command.downgrade(_alembic(connection, database.secrets), "0003")
            settings = connection.execute(text("SELECT active FROM llm_settings")).scalars().all()
            kinds = connection.execute(text("SELECT kind FROM llm_providers")).scalars().all()

    assert settings == active
    assert sorted(kinds) == ["ollama_cloud", "openai"]


async def test_migrated_providers_are_listed_in_catalogue_order(
    v0003_url: str, master_key: MasterKey
) -> None:
    """v0003 kept no creation order. Every preset migrates, named after its label, in the
    settings screen's order, whatever order its rows were written in."""
    catalogue = [
        "ollama",
        "ollama_cloud",
        "openai",
        "anthropic",
        "gemini",
        "openai_compatible",
        "anthropic_compatible",
    ]
    rows = [
        V0003Provider(kind, f"https://{kind}.example/v1", f"{kind}-model", _new_key())
        for kind in reversed(catalogue)
    ]
    build_v0003_database(v0003_url, master_key, rows, active="gemini")

    with _opened(v0003_url, master_key) as database:
        saved = await SqlLlmConfigRepository(database).load()

    assert saved is not None
    assert [provider.name for provider in saved.providers] == [
        "Ollama",
        "Ollama Cloud",
        "OpenAI",
        "Anthropic",
        "Google Gemini",
        "OpenAI-compatible",
        "Anthropic-compatible",
    ]
    assert [
        (provider.kind, provider.base_url, provider.api_key.get_secret_value())
        for provider in saved.providers
    ] == [(row.kind, row.base_url, row.api_key) for row in reversed(rows)]
    gemini = saved.providers[catalogue.index("gemini")]
    assert saved.tasks == {"conversation": TaskAssignment(gemini.id, "gemini-model")}


@pytest.mark.parametrize(
    "active", [None, "openai"], ids=["no llm_settings row", "the active preset has no row"]
)
async def test_migration_without_a_usable_active_provider(
    v0003_url: str, master_key: MasterKey, active: str | None
) -> None:
    """Provider rows but no active one to use: v0003 ignored them and the environment applied.
    The providers migrate with their keys, and no task is written, so the environment's
    provider keeps the conversation."""
    key = _new_key()
    build_v0003_database(
        v0003_url,
        master_key,
        [V0003Provider("ollama_cloud", CLOUD_URL, "gpt-oss:120b", key)],
        active=active,
    )

    with _opened(v0003_url, master_key) as database:
        saved = await SqlLlmConfigRepository(database).load()
        with database.engine.connect() as connection:
            tasks = connection.execute(text("SELECT count(*) FROM llm_tasks")).scalar_one()

    assert saved is not None
    [cloud] = saved.providers
    assert (cloud.name, cloud.kind, cloud.base_url, cloud.api_key.get_secret_value()) == (
        "Ollama Cloud",
        "ollama_cloud",
        CLOUD_URL,
        key,
    )
    assert saved.tasks == {}
    assert tasks == 0


async def test_migration_of_a_preset_this_version_does_not_know(
    v0003_url: str, master_key: MasterKey, caplog: pytest.LogCaptureFixture
) -> None:
    """A v0003 row of an unknown preset (which v0003 skipped with a warning) migrates anyway:
    after the known presets, named after its kind, its key sealed again. Loading skips it as it
    skips any unknown preset, so the conversation that used it dangles (the domain drops it)."""
    unknown_key, cloud_key = _new_key(), _new_key()
    mistral_url = "https://api.mistral.example/v1"
    build_v0003_database(
        v0003_url,
        master_key,
        [
            V0003Provider("mistral", mistral_url, "mistral-large", unknown_key),
            V0003Provider("ollama_cloud", CLOUD_URL, "gpt-oss:120b", cloud_key),
        ],
        active="mistral",
    )

    with caplog.at_level(logging.WARNING), _opened(v0003_url, master_key) as database:
        saved = await SqlLlmConfigRepository(database).load()
        with database.engine.connect() as connection:
            rows = connection.execute(
                text(
                    "SELECT id, name, kind, base_url, api_key FROM llm_providers ORDER BY position"
                )
            ).all()

    assert [(row.name, row.kind) for row in rows] == [
        ("Ollama Cloud", "ollama_cloud"),
        ("mistral", "mistral"),
    ]
    unknown = rows[1]
    reopened = column_box(master_key).open(unknown.api_key, _key_context(unknown.id, mistral_url))
    assert reopened == unknown_key
    assert saved is not None
    [cloud] = saved.providers
    assert (cloud.name, cloud.api_key.get_secret_value()) == ("Ollama Cloud", cloud_key)
    assert saved.tasks == {"conversation": TaskAssignment(unknown.id, "mistral-large")}
    assert "unknown kind 'mistral'" in caplog.text
    assert unknown_key not in caplog.text
    assert cloud_key not in caplog.text


@pytest.mark.parametrize(
    "attributes",
    [{}, {"secrets": bytes(32)}],
    ids=["no secrets attribute", "a raw key instead of a SecretBox"],
)
async def test_the_upgrade_needs_the_secret_box(
    v0003_url: str, master_key: MasterKey, attributes: dict[str, object]
) -> None:
    """Revision 0004 seals keys again, so it refuses to run without the box, and it does so
    before it touches anything: the file stays at 0003 and the next start migrates every key."""
    key = _new_key()
    build_v0003_database(
        v0003_url,
        master_key,
        [V0003Provider("ollama_cloud", CLOUD_URL, "gpt-oss:120b", key)],
        active="ollama_cloud",
    )
    engine = encrypted_engine(v0003_url, master_key)
    try:
        with (
            pytest.raises(TypeError, match=r"attributes\['secrets'\]"),
            engine.begin() as connection,
        ):
            command.upgrade(_alembic_with(connection, attributes), "head")
        with engine.connect() as connection:
            version = connection.execute(text("SELECT version_num FROM alembic_version")).scalar()
    finally:
        engine.dispose()

    with _opened(v0003_url, master_key) as database:
        saved = await SqlLlmConfigRepository(database).load()

    assert version == "0003"
    assert saved is not None
    [cloud] = saved.providers
    assert cloud.api_key.get_secret_value() == key
    assert saved.tasks == {"conversation": TaskAssignment(cloud.id, "gpt-oss:120b")}


async def test_the_downgrade_needs_the_secret_box(database: Database) -> None:
    """Going back to 0003 seals keys again too: without the box it refuses, and nothing saved
    is touched."""
    repository = SqlLlmConfigRepository(database)
    key = _new_key()
    await repository.save(_settings(key))

    with (
        pytest.raises(TypeError, match=r"attributes\['secrets'\]"),
        database.engine.begin() as connection,
    ):
        command.downgrade(_alembic_with(connection, {}), "0003")

    assert await repository.load() == _settings(key)


@contextmanager
def _disk_full_on(statement_start: str) -> Iterator[None]:
    """Every engine fails the statements that start with `statement_start`, as SQLite fails a
    write when the disk is full."""

    def fail(_connection: object, _cursor: object, statement: str, *_: object) -> None:
        if statement.startswith(statement_start):
            full = sqlite3.OperationalError("database or disk is full")
            raise OperationalError(statement, None, full)

    event.listen(Engine, "before_cursor_execute", fail)
    try:
        yield
    finally:
        event.remove(Engine, "before_cursor_execute", fail)


async def test_a_migration_that_fails_halfway_loses_nothing(
    v0003_url: str, master_key: MasterKey
) -> None:
    """Revision 0004 drops the 0003 tables before it writes the new rows. When a write fails
    after the drops (a full disk, a killed process), the drops are undone with it: the api does
    not start this time, and the next start migrates the same providers and keys."""
    key = _new_key()
    build_v0003_database(
        v0003_url,
        master_key,
        [V0003Provider("ollama_cloud", CLOUD_URL, "gpt-oss:120b", key)],
        active="ollama_cloud",
    )

    with _disk_full_on("INSERT INTO llm_providers"), pytest.raises(DatabaseKeyError):
        open_database(v0003_url, master_key)

    with _opened(v0003_url, master_key) as database:
        saved = await SqlLlmConfigRepository(database).load()
    assert saved is not None
    [cloud] = saved.providers
    assert (cloud.name, cloud.api_key.get_secret_value()) == ("Ollama Cloud", key)
    assert saved.tasks == {"conversation": TaskAssignment(cloud.id, "gpt-oss:120b")}


async def test_downgrade_keeps_the_conversation_provider_else_the_first_of_each_preset(
    v0003_url: str, master_key: MasterKey
) -> None:
    """0003 holds one provider per preset. With the conversation on the second of two OpenAI
    providers, 0003 keeps that one (its URL, its key, the conversation's model) and makes OpenAI
    active; a preset the conversation does not use keeps its first provider. Every kept key is
    sealed again for 0003, bound to its preset and URL, so the 0003 code opens it."""
    cloud_key, openai_key, work_key = _new_key(), _new_key(), _new_key()
    work_url = "https://proxy.example/v1"
    build_v0003_database(
        v0003_url, master_key, _cloud_and_openai(cloud_key, openai_key), active="ollama_cloud"
    )
    with _opened(v0003_url, master_key) as database:
        repository = SqlLlmConfigRepository(database)
        migrated = await repository.load()
        assert migrated is not None
        cloud = next(provider for provider in migrated.providers if provider.kind == "ollama_cloud")
        work = _provider(FIRST_ID, "Work OpenAI", "openai", work_url, work_key)
        backup = _provider(
            SECOND_ID, "Cloud backup", "ollama_cloud", "https://backup.example", _new_key()
        )
        await repository.save(
            SavedLlmSettings(
                providers=(*migrated.providers, work, backup),
                tasks={
                    "conversation": TaskAssignment(work.id, "gpt-5.1"),
                    "corrections": TaskAssignment(cloud.id, "gpt-oss:20b"),
                },
            )
        )

        with database.engine.begin() as connection:
            command.downgrade(_alembic(connection, database.secrets), "0003")
            active = connection.execute(text("SELECT active FROM llm_settings")).scalars().all()
            rows = connection.execute(
                text("SELECT kind, base_url, model, api_key FROM llm_providers")
            ).all()

    box = column_box(master_key)
    by_kind = {row.kind: row for row in rows}
    assert active == ["openai"]
    assert sorted(by_kind) == ["ollama_cloud", "openai"]
    openai, cloud_row = by_kind["openai"], by_kind["ollama_cloud"]
    assert (openai.base_url, openai.model) == (work_url, "gpt-5.1")
    assert box.open(openai.api_key, v0003_key_context("openai", work_url)) == work_key
    # The corrections' model is not kept: 0003 kept one model per preset, and this one is idle.
    assert (cloud_row.base_url, cloud_row.model) == (CLOUD_URL, "")
    assert box.open(cloud_row.api_key, v0003_key_context("ollama_cloud", CLOUD_URL)) == cloud_key


async def test_up_down_and_up_again_keeps_the_conversation_and_every_key(
    v0003_url: str, master_key: MasterKey
) -> None:
    """A user who tries the new version, goes back to the old one and returns loses nothing
    0003 could hold: every provider with its key, and the conversation with its model."""
    cloud_key, openai_key = _new_key(), _new_key()
    build_v0003_database(
        v0003_url, master_key, _cloud_and_openai(cloud_key, openai_key), active="ollama_cloud"
    )

    with _opened(v0003_url, master_key) as database:
        with database.engine.begin() as connection:
            command.downgrade(_alembic(connection, database.secrets), "0003")
        migrate(database.engine, database.secrets)
        saved = await SqlLlmConfigRepository(database).load()

    assert saved is not None
    assert [
        (provider.name, provider.kind, provider.base_url, provider.api_key.get_secret_value())
        for provider in saved.providers
    ] == [
        ("Ollama Cloud", "ollama_cloud", CLOUD_URL, cloud_key),
        ("OpenAI", "openai", OPENAI_URL, openai_key),
    ]
    assert saved.tasks == {"conversation": TaskAssignment(saved.providers[0].id, "gpt-oss:120b")}


def test_the_downgrade_restores_the_0003_tables(
    database: Database, tmp_path: Path, master_key: MasterKey
) -> None:
    """The 0003 code reads what the downgrade recreates: the very tables revision 0003 made."""

    def llm_schema(connection: Connection) -> set[tuple[str, str, str | None]]:
        rows = connection.execute(
            text(
                "SELECT type, name, sql FROM sqlite_master "
                "WHERE tbl_name IN ('llm_settings', 'llm_providers', 'llm_tasks')"
            )
        )
        return {(row.type, row.name, row.sql) for row in rows}

    reference_url = f"sqlite:///{tmp_path}/reference.db"
    build_v0003_database(reference_url, master_key)
    reference = encrypted_engine(reference_url, master_key)
    try:
        with reference.connect() as connection:
            expected = llm_schema(connection)
    finally:
        reference.dispose()

    with database.engine.begin() as connection:
        command.downgrade(_alembic(connection, database.secrets), "0003")
        downgraded = llm_schema(connection)

    assert downgraded == expected


async def test_the_v0003_builder_runs_as_a_script(
    v0003_url: str, master_key: MasterKey, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The end-to-end upgrade flow seeds its database this way, with the api's variables."""
    key = _new_key()
    rows = {
        "active": "ollama_cloud",
        "providers": [
            {"kind": "ollama_cloud", "base_url": CLOUD_URL, "model": "gpt-oss:120b", "api_key": key}
        ],
    }
    monkeypatch.setenv("VT_DATABASE_URL", v0003_url)
    monkeypatch.setenv("VT_SECRET_KEY", base64.b64encode(master_key.value).decode())
    monkeypatch.setattr("sys.stdin", io.StringIO(json.dumps(rows)))

    main()

    with _opened(v0003_url, master_key) as database:
        saved = await SqlLlmConfigRepository(database).load()
    assert saved is not None
    [cloud] = saved.providers
    assert (cloud.name, cloud.api_key.get_secret_value()) == ("Ollama Cloud", key)
    assert saved.tasks == {"conversation": TaskAssignment(cloud.id, "gpt-oss:120b")}


# ---------------------------------------------------------------- migration 0005


def _build_database_at(url: str, master: MasterKey, revision: str) -> None:
    """A new encrypted database at `url`, migrated only up to `revision`. Its schema comes from
    the migrations themselves, as `build_v0003_database` builds a 0003 one, so it stays that
    revision's whatever later ones change. Blocking."""
    path = sqlite_path(url)
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    path.touch(mode=0o600, exist_ok=False)
    engine = encrypted_engine(url, master)
    try:
        with engine.begin() as connection:
            command.upgrade(_alembic(connection, column_box(master)), revision)
    finally:
        engine.dispose()


def _table_names(connection: Connection) -> set[str]:
    rows = connection.execute(text("SELECT name FROM sqlite_master WHERE type='table'"))
    return {name for (name,) in rows}


async def test_migration_0005_up_and_down(tmp_path: Path, master_key: MasterKey) -> None:
    """From a database at 0004, revision 0005 adds `notebook_settings` and nothing else, and
    going back down removes it. Opened by the api again, the file is at head, nothing is saved
    yet, and the tables and the migrations agree."""
    url = f"sqlite:///{tmp_path}/voice-tutor.db"
    _build_database_at(url, master_key, "0004")
    box = column_box(master_key)
    engine = encrypted_engine(url, master_key)
    try:
        with engine.begin() as connection:
            before = _table_names(connection)
            command.upgrade(_alembic(connection, box), "0005")
            upgraded = _table_names(connection)
            command.downgrade(_alembic(connection, box), "0004")
            downgraded = _table_names(connection)
            version = connection.execute(text("SELECT version_num FROM alembic_version")).scalar()
    finally:
        engine.dispose()

    assert "notebook_settings" not in before
    assert upgraded == before | {"notebook_settings"}
    assert downgraded == before
    assert version == "0004"

    with _opened(url, master_key) as database:
        assert await SqlNotebookSettingsRepository(database).load() is None
        with database.engine.connect() as connection:
            differences = compare_metadata(MigrationContext.configure(connection), Base.metadata)
    assert differences == []


# ---------------------------------------------------------------- learner profile


async def test_learner_profile_round_trip(database: Database) -> None:
    repository = SqlLearnerProfileRepository(database)
    assert await repository.load() is None

    await repository.save(LearnerProfile(level="A2", explanations="english"))
    await repository.save(LearnerProfile(level="C1", explanations="native"))

    assert await repository.load() == LearnerProfile(level="C1", explanations="native")


# ---------------------------------------------------------------- speech settings


def _speech_settings(**changes: object) -> SpeechSettings:
    values: dict[str, object] = {
        "stt_model": "Systran/faster-distil-whisper-small.en",
        "stt_engine": "openai",
        "stt_gpu_model": DEFAULT_GPU_MODEL,
        "tts_model": "speaches-ai/Kokoro-82M-v1.0-ONNX",
        "tts_voice": "af_heart",
        "tts_speed": 0.95,
        "max_turn_s": 120,
    }
    return SpeechSettings.model_validate(values | changes)


async def test_speech_settings_round_trip(database: Database) -> None:
    repository = SqlSpeechSettingsRepository(database)
    assert await repository.load() is None

    await repository.save(_speech_settings())
    await repository.save(_speech_settings(tts_voice="am_adam", tts_speed=1.1, max_turn_s=300))

    assert await repository.load() == _speech_settings(
        tts_voice="am_adam", tts_speed=1.1, max_turn_s=300
    )

    gpu = _speech_settings(
        stt_engine="whispercpp", stt_gpu_model="ggerganov/whisper.cpp/ggml-medium.en-q5_0.bin"
    )
    await repository.save(gpu)
    assert await repository.load() == gpu


async def test_speech_settings_saved_before_the_engine_choice_use_speaches(
    database: Database,
) -> None:
    """Migration 0003 gives a row saved before it Speaches and no GPU choice (`""`, which the
    service reads as `VT_STT_GPU_MODEL`); going back down drops both columns, and up again
    works."""
    with database.engine.begin() as connection:
        command.downgrade(_alembic(connection, database.secrets), "0002")
        columns = [row[1] for row in connection.execute(text("PRAGMA table_info(speech_settings)"))]
        assert "stt_engine" not in columns
        assert "stt_gpu_model" not in columns
        connection.execute(
            text(
                "INSERT INTO speech_settings (id, stt_model, tts_model, tts_voice, tts_speed, "
                "max_turn_s) VALUES (1, 'Systran/faster-whisper-small.en', "
                "'speaches-ai/Kokoro-82M-v1.0-ONNX', 'am_adam', 1.1, 180)"
            )
        )

    migrate(database.engine, database.secrets)

    saved = await SqlSpeechSettingsRepository(database).load()
    assert saved is not None
    assert (saved.stt_engine, saved.stt_gpu_model) == ("openai", "")
    assert saved == _speech_settings(
        stt_model="Systran/faster-whisper-small.en",
        stt_gpu_model="",
        tts_voice="am_adam",
        tts_speed=1.1,
        max_turn_s=180,
    )
    with database.engine.begin() as connection:  # down and up again, with the row in it
        command.downgrade(_alembic(connection, database.secrets), "0002")
    migrate(database.engine, database.secrets)
    assert await SqlSpeechSettingsRepository(database).load() == saved


async def test_unreadable_speech_settings_fall_back(
    database: Database, caplog: pytest.LogCaptureFixture
) -> None:
    repository = SqlSpeechSettingsRepository(database)
    await repository.save(_speech_settings())
    with database.engine.begin() as connection:
        connection.execute(text("UPDATE speech_settings SET max_turn_s = 5"))

    with caplog.at_level(logging.WARNING):
        assert await repository.load() is None

    assert "unreadable saved speech settings" in caplog.text


# ---------------------------------------------------------------- notebook settings


async def test_notebook_settings_round_trip(database: Database) -> None:
    """Nothing saved: `None`, and `VT_NOTES_DIR` applies. Every save updates the single row,
    a folder of `None` included (back to `VT_NOTES_DIR`)."""
    repository = SqlNotebookSettingsRepository(database)
    assert await repository.load() is None

    await repository.save(NotebookSettings(folder="/x", auto_material=True))
    assert await repository.load() == NotebookSettings(folder="/x", auto_material=True)

    await repository.save(NotebookSettings(folder=None, auto_material=False))
    assert await repository.load() == NotebookSettings(folder=None, auto_material=False)

    parent = "/home/learner/Inglés/"
    longest = NotebookSettings(folder=parent + "ñ" * (1024 - len(parent)), auto_material=True)
    await repository.save(longest)
    assert await repository.load() == longest

    with database.engine.connect() as connection:
        ids = connection.execute(text("SELECT id FROM notebook_settings")).scalars().all()
    assert ids == [1]


def test_the_notebook_settings_table(database: Database) -> None:
    """A single row (`id = 1`): the folder (`NULL` for `VT_NOTES_DIR`, at most 1024 characters)
    and Automatic material, off unless saved on."""
    with database.engine.connect() as connection:
        columns = {
            name: (kind, bool(not_null))
            for _cid, name, kind, not_null, _default, _pk in connection.execute(
                text("PRAGMA table_info(notebook_settings)")
            )
        }

    assert columns == {
        "id": ("INTEGER", True),
        "folder": ("VARCHAR(1024)", False),
        "auto_material": ("BOOLEAN", True),
        "updated_at": ("DATETIME", True),
    }
    with pytest.raises(IntegrityError), database.engine.begin() as connection:
        connection.execute(text("INSERT INTO notebook_settings (id, auto_material) VALUES (2, 1)"))


async def test_a_notebook_settings_row_without_automatic_material_reads_it_as_off(
    database: Database,
) -> None:
    """`auto_material` defaults to false in the database itself, so a row written without it
    (by hand, or by a later revision's downgrade) means "only what you ask for"."""
    with database.engine.begin() as connection:
        connection.execute(text("INSERT INTO notebook_settings (id) VALUES (1)"))

    saved = await SqlNotebookSettingsRepository(database).load()

    assert saved == NotebookSettings(folder=None, auto_material=False)


async def test_unreadable_notebook_settings_fall_back(
    database: Database, caplog: pytest.LogCaptureFixture
) -> None:
    """A folder longer than 1024 characters, written past the api (SQLite does not enforce a
    `VARCHAR` length): the settings read as not saved, so `VT_NOTES_DIR` applies and Automatic
    material is off, with a warning. The next save from Settings repairs the row."""
    repository = SqlNotebookSettingsRepository(database)
    await repository.save(NotebookSettings(folder="/home/learner/notes", auto_material=True))
    with database.engine.begin() as connection:
        connection.execute(
            text("UPDATE notebook_settings SET folder = :folder"), {"folder": "/" + "x" * 1024}
        )

    with caplog.at_level(logging.WARNING):
        assert await repository.load() is None

    assert "unreadable saved notebook settings" in caplog.text
    repaired = NotebookSettings(folder="/media/usb/English", auto_material=False)
    await repository.save(repaired)
    assert await repository.load() == repaired


# ---------------------------------------------------------------- saves that overlap


@pytest.mark.parametrize(
    ("held", "other"),
    [
        ("speech_settings", "learner_profile"),
        ("learner_profile", "speech_settings"),
        ("notebook_settings", "speech_settings"),
    ],
)
async def test_a_save_that_another_commits_under_waits_instead_of_failing(
    database: Database, held: str, other: str
) -> None:
    """Two requests save at once: another save starts while the held one is inside its
    transaction, at its write. Neither fails, and both land. The other save may commit there, on
    another connection; the held write then waits its turn instead of failing at once with
    "database is locked" (in WAL mode, a transaction begun with a plain, deferred BEGIN cannot
    write once another connection has committed after its first read, so saves write first).
    Or the other save waits for the held one to finish, when database work takes turns
    (`test_database_work_never_overlaps`)."""
    speech = SqlSpeechSettingsRepository(database)
    learner = SqlLearnerProfileRepository(database)
    notebook = SqlNotebookSettingsRepository(database)
    await speech.save(_speech_settings())
    await learner.save(LearnerProfile(level="A2", explanations="english"))
    await notebook.save(NotebookSettings(folder="/home/learner/notes"))
    new_speech = _speech_settings(tts_voice="am_adam")
    new_profile = LearnerProfile(level="C1", explanations="native")
    new_notebook = NotebookSettings(folder="/media/usb/English", auto_material=True)
    saved: dict[str, object] = {
        "speech_settings": new_speech,
        "learner_profile": new_profile,
        "notebook_settings": new_notebook,
    }
    saves: dict[str, Callable[[], Awaitable[None]]] = {
        "speech_settings": partial(speech.save, new_speech),
        "learner_profile": partial(learner.save, new_profile),
        "notebook_settings": partial(notebook.save, new_notebook),
    }
    loads: dict[str, Callable[[], Awaitable[object]]] = {
        "speech_settings": speech.load,
        "learner_profile": learner.load,
        "notebook_settings": notebook.load,
    }

    # The held save has begun its transaction: its UPDATE is the write.
    async with _another_save_before(
        database, lambda statement: statement.startswith(f"UPDATE {held}"), saves[other]
    ) as between_read_and_write:
        await saves[held]()

    assert between_read_and_write.is_set()
    assert await loads[held]() == saved[held]
    assert await loads[other]() == saved[other]


# ---------------------------------------------------------------- one connection at a time


FIRST_HOLD_S = 0.5
"""How long the first connection that `test_database_work_never_overlaps` checks out waits
for a second one. When database work takes turns, no second one comes until it is back, and
the test takes that much longer."""

THREADS = 4
"""Worker threads in `test_database_work_never_overlaps`: fewer than the 5 connections the pool
keeps."""


async def test_database_work_never_overlaps(database: Database) -> None:
    """sqlcipher3 declares DB-API `threadsafety = 1`: threads may share the module, never a
    connection. The repositories run every load, save and clear in a worker thread, and the pool
    hands its connections from one thread to the next. With several in use at once under
    parallel requests, one thread closed a connection while another ran a statement on it, and
    the api died of SIGSEGV. So database work takes turns: while one operation holds a
    connection, no other is checked out, however many requests come at once. All of them still
    succeed."""
    # Connections used at once crash today's driver, which would end the test run instead of
    # failing this test. So the driver is kept safe, without changing what is counted: the
    # connections are opened beforehand, fewer threads run than the pool keeps (none is opened
    # or closed meanwhile), and a checked-out connection runs its statements only once it holds
    # `gate`.
    warm = [database.engine.connect() for _ in range(THREADS)]
    for connection in warm:
        connection.close()
    to_thread.current_default_thread_limiter().total_tokens = THREADS
    gate = threading.Lock()
    guard = threading.Lock()
    in_use = 0
    most_in_use = 0
    checkouts = 0
    another = threading.Event()

    def checkout(*_: object) -> None:
        nonlocal in_use, most_in_use, checkouts
        with guard:
            in_use += 1
            most_in_use = max(most_in_use, in_use)
            checkouts += 1
            first = checkouts == 1
            if not first:
                another.set()
        if first:  # kept while the other operations start, so an overlap cannot be missed
            another.wait(FIRST_HOLD_S)
        gate.acquire()

    def checkin(*_: object) -> None:
        nonlocal in_use
        with guard:
            in_use -= 1
        gate.release()

    event.listen(database.engine, "checkout", checkout)
    event.listen(database.engine, "checkin", checkin)
    llm = SqlLlmConfigRepository(database)
    speech = SqlSpeechSettingsRepository(database)
    learner = SqlLearnerProfileRepository(database)
    notebook = SqlNotebookSettingsRepository(database)
    levels: tuple[CefrLevel, ...] = ("A1", "A2", "B1", "B2", "C1")
    operations: list[Callable[[], Awaitable[object]]] = []
    for turn, level in enumerate(levels):
        operations += [
            llm.load,
            partial(llm.save, _settings(_new_key())),
            llm.clear,
            speech.load,
            partial(speech.save, _speech_settings(max_turn_s=120 + 30 * turn)),
            learner.load,
            partial(learner.save, LearnerProfile(level=level, explanations="native")),
            notebook.load,
            partial(notebook.save, NotebookSettings(folder=f"/notes/{level}")),
        ]

    results = await asyncio.gather(
        *(operation() for operation in operations), return_exceptions=True
    )

    assert most_in_use == 1, f"{most_in_use} connections were in use at once"
    assert checkouts >= len(operations)
    assert [result for result in results if isinstance(result, BaseException)] == []


# ---------------------------------------------------------------- closing while in use


CLOSE_HOLD_S = 0.5
"""How long the closing tests keep an operation inside its session while `close()` runs. When
closing waits for the operation, as it must, each test takes that much longer."""

CLOSE_WAIT_S = 10
"""The longest any wait in the closing tests lasts, so a failure never hangs the run."""


def test_closing_waits_for_the_operation_in_progress(database: Database) -> None:
    """The api shuts down (or the desktop window closes) while an operation still runs in a
    worker thread. The sqlcipher dialect's pool (`SingletonThreadPool`) closes every connection
    it handed out when disposed of, the one in use too: the api died of SIGSEGV in
    `sqlite3_column_name` when a statement was running on it. So `close()` waits for the
    operation in progress: the session keeps a working connection until it ends, and only then
    does `close()` return."""
    # A statement running when its connection is closed crashes the driver, which would end the
    # test run instead of failing this test. So the operation waits between statements, never
    # during one, and its next statement runs only once `close()` is seen waiting.
    inside = threading.Event()
    query_again = threading.Event()
    queried_again = threading.Event()
    leave = threading.Event()
    seen: list[int] = []
    errors: list[BaseException] = []

    def operation() -> None:
        try:
            with database.session() as session:
                seen.append(session.execute(text("SELECT 1")).scalar_one())
                inside.set()
                query_again.wait(CLOSE_WAIT_S)
                seen.append(session.execute(text("SELECT 2")).scalar_one())
                queried_again.set()
                leave.wait(CLOSE_WAIT_S)
        except Exception as error:  # checked below, not lost in the thread
            errors.append(error)

    worker = threading.Thread(target=operation)
    closer = threading.Thread(target=database.close)
    worker.start()
    try:
        assert inside.wait(CLOSE_WAIT_S), errors
        closer.start()
        closer.join(CLOSE_HOLD_S)
        assert closer.is_alive(), "close() returned while a session was still using its connection"

        query_again.set()
        assert queried_again.wait(CLOSE_WAIT_S), errors
        assert seen == [1, 2]
        assert closer.is_alive(), "close() returned while a session was still using its connection"

        leave.set()
        closer.join(CLOSE_WAIT_S)
        assert not closer.is_alive(), "close() did not return once the session ended"
    finally:
        query_again.set()
        leave.set()
        worker.join(CLOSE_WAIT_S)
        if closer.ident is not None:
            closer.join(CLOSE_WAIT_S)
    assert errors == []


async def test_closing_at_shutdown_waits_for_a_load_in_a_worker_thread(database: Database) -> None:
    """As at the api's shutdown: a settings load runs in a worker thread, and the container
    closes the database from the event loop (`build_container`). `close()` returns only once
    the load has ended its session, and the load still gets the saved settings."""
    notebook = SqlNotebookSettingsRepository(database)
    saved = NotebookSettings(folder="/home/learner/notes", auto_material=True)
    await notebook.save(saved)
    armed = threading.Event()
    begun = threading.Event()
    release = threading.Event()
    ended = threading.Event()

    def hold(_connection: Connection) -> None:
        # After the load's BEGIN, before its SELECT: between statements (see the test above).
        if armed.is_set() and not begun.is_set():
            begun.set()
            release.wait(CLOSE_WAIT_S)

    def checkin(*_: object) -> None:
        if begun.is_set():
            ended.set()

    event.listen(database.engine, "begin", hold)
    event.listen(database.engine, "checkin", checkin)
    outcome: list[NotebookSettings | BaseException | None] = []

    async def load() -> None:
        try:
            outcome.append(await notebook.load())
        except Exception as error:  # checked below
            outcome.append(error)

    armed.set()
    loading = asyncio.create_task(load())
    release_later = threading.Timer(CLOSE_HOLD_S, release.set)
    try:
        assert await to_thread.run_sync(begun.wait, CLOSE_WAIT_S)
        release_later.start()
        database.close()  # on the event loop's thread, as the container's exit stack calls it
        assert ended.is_set(), "close() returned while a load was still using its connection"
    finally:
        release.set()
        release_later.cancel()
        await loading
    assert outcome == [saved]
