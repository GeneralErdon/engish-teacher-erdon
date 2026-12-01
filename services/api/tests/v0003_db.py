"""A database as the api left it at revision 0003, before the provider registry.

Revision 0003 stores one `llm_providers` row per preset (`kind`), each with the last model typed
for it and its API key sealed under `llm_providers.api_key|{kind}|{base_url}`, and the active
preset in the single `llm_settings` row. The storage tests build one to test migration 0004, and
the end-to-end upgrade flow seeds one before the api starts, with the api's own variables:

    VT_DATABASE_URL=sqlite:///... VT_SECRET_KEY=<base64> \\
        uv run python services/api/tests/v0003_db.py < rows.json

`rows.json` is `{"active": "ollama_cloud", "providers": [{"kind": "ollama_cloud",
"base_url": "https://ollama.com", "model": "gpt-oss:120b", "api_key": "..."}]}`. Empty input, or
no `"active"`, means nothing saved from the UI. Keys come on stdin, never on the command line.

The schema comes from the migrations themselves (`alembic upgrade 0003`), not from today's
tables, so the database stays a 0003 one whatever later revisions change.
"""

import json
import os
import sys
from collections.abc import Sequence
from dataclasses import dataclass, field
from pathlib import Path

from alembic import command
from alembic.config import Config
from sqlalchemy import URL, Engine, create_engine, text

from vt_api.adapters.secret_box import SecretBox, derive_key
from vt_api.adapters.secret_key import MasterKey, SecretKeyError, load_master_key
from vt_api.adapters.sql.database import MIGRATIONS, sqlite_path

REVISION = "0003"


def v0003_key_context(kind: str, base_url: str) -> str:
    """What revision 0003 bound a sealed key to: its preset and URL."""
    return f"llm_providers.api_key|{kind}|{base_url}"


def column_box(master: MasterKey) -> SecretBox:
    """The box that seals secret columns, derived from the master key as `open_database` does."""
    return SecretBox(derive_key(master.value, "columns"))


def encrypted_engine(url: str, master: MasterKey) -> Engine:
    """An engine on the SQLCipher file at `url`, keyed as `open_database` keys it, that runs no
    migration: tests use it to drive Alembic on a database left at an older revision."""
    # The file key, as `open_database` derives it: a raw 256-bit SQLCipher key.
    raw_key = derive_key(master.value, "sqlcipher").hex()
    return create_engine(
        URL.create("sqlite+pysqlcipher", password=f"x'{raw_key}'", database=str(sqlite_path(url)))
    )


@dataclass(frozen=True, slots=True)
class V0003Provider:
    """One `llm_providers` row of revision 0003."""

    kind: str
    base_url: str
    model: str
    api_key: str = field(default="", repr=False)
    """Sealed under the 0003 context with the database's column key. `""` stores no key."""
    sealed_api_key: bytes | None = field(default=None, repr=False)
    """Stored as is instead of `api_key`, e.g. a key sealed with a master key that was lost."""


def build_v0003_database(
    url: str,
    master: MasterKey,
    providers: Sequence[V0003Provider] = (),
    *,
    active: str | None = None,
) -> None:
    """Create a new encrypted database at `url`, migrated to 0003, holding these rows.

    `active=None` leaves `llm_settings` empty: nothing was saved from the UI. Refuses to touch
    an existing file. Opening the result with `open_database` upgrades it to the latest
    revision. Blocking.
    """
    path = sqlite_path(url)
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    path.touch(mode=0o600, exist_ok=False)
    engine = encrypted_engine(url, master)
    secrets = column_box(master)
    try:
        with engine.begin() as connection:
            config = Config()
            config.set_main_option("script_location", MIGRATIONS)
            config.attributes["connection"] = connection
            config.attributes["secrets"] = secrets
            command.upgrade(config, REVISION)
            for provider in providers:
                connection.execute(
                    text(
                        "INSERT INTO llm_providers (kind, base_url, model, api_key) "
                        "VALUES (:kind, :base_url, :model, :api_key)"
                    ),
                    {
                        "kind": provider.kind,
                        "base_url": provider.base_url,
                        "model": provider.model,
                        "api_key": _sealed(provider, secrets),
                    },
                )
            if active is not None:
                connection.execute(
                    text("INSERT INTO llm_settings (id, active) VALUES (1, :active)"),
                    {"active": active},
                )
    finally:
        engine.dispose()


def _sealed(provider: V0003Provider, secrets: SecretBox) -> bytes | None:
    if provider.sealed_api_key is not None:
        return provider.sealed_api_key
    if not provider.api_key:
        return None
    return secrets.seal(provider.api_key, v0003_key_context(provider.kind, provider.base_url))


def main() -> None:
    """Build the database described on stdin, at `VT_DATABASE_URL`, with `VT_SECRET_KEY`."""
    url = os.environ.get("VT_DATABASE_URL")
    encoded_key = os.environ.get("VT_SECRET_KEY")
    if not url or not encoded_key:
        sys.exit("v0003_db.py needs VT_DATABASE_URL and VT_SECRET_KEY, as the api does.")
    try:
        master = load_master_key(environment=encoded_key, key_file=Path(os.devnull), keyring=None)
    except SecretKeyError as error:
        sys.exit(str(error))
    rows = json.loads(sys.stdin.read() or "{}")
    providers = [
        V0003Provider(
            kind=row["kind"],
            base_url=row["base_url"],
            model=row["model"],
            api_key=row.get("api_key", ""),
        )
        for row in rows.get("providers", [])
    ]
    build_v0003_database(url, master, providers, active=rows.get("active"))


if __name__ == "__main__":
    main()
