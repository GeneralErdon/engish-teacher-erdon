"""The encrypted database and its repositories, on real SQLCipher files in a temp directory."""

import base64
import io
import json
import logging
import secrets
import sqlite3
from collections.abc import Iterator, Mapping
from contextlib import closing, contextmanager
from pathlib import Path
from uuid import UUID

import pytest
from alembic import command
from alembic.autogenerate import compare_metadata
from alembic.config import Config
from alembic.migration import MigrationContext
from anyio import from_thread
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
from vt_api.adapters.sql.speech_settings import SqlSpeechSettingsRepository
from vt_api.adapters.sql.tables import Base
from vt_api.domain.llm import RegisteredProvider, SavedLlmSettings, TaskAssignment
from vt_api.domain.speech import DEFAULT_GPU_MODEL
from vt_contracts.learner import LearnerProfile
from vt_contracts.llm import ProviderKind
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
    """`load` reads two tables. When another request's save commits between the two reads, the
    result is still one whole save, never one save's providers with the other's tasks (which
    would send the conversation back to the environment's provider for no reason)."""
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
    saved_between = False

    def save_between_the_reads(
        _connection: object, _cursor: object, statement: str, *_: object
    ) -> None:
        nonlocal saved_between
        if not saved_between and statement.startswith("SELECT") and "llm_tasks" in statement:
            saved_between = True
            from_thread.run(repository.save, after)  # load runs in a worker thread

    event.listen(database.engine, "before_cursor_execute", save_between_the_reads)
    try:
        loaded = await repository.load()
    finally:
        event.remove(database.engine, "before_cursor_execute", save_between_the_reads)

    assert saved_between
    assert loaded in (before, after)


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
