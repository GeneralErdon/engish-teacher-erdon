import importlib.util
import os
import secrets
import sys
from collections.abc import Iterator
from pathlib import Path

import pytest

from vt_api.adapters.secret_key import MasterKey
from vt_api.adapters.sql.database import Database, open_database
from vt_api.adapters.sql.learner_profile import SqlLearnerProfileRepository
from vt_api.domain.speech import DEFAULT_GPU_MODEL
from vt_api.services.learner import LearnerService
from vt_contracts.learner import LearnerProfile
from vt_contracts.speech import SpeechSettings

# Never touch the developer's real keyring: with this backend, there is none.
os.environ["PYTHON_KEYRING_BACKEND"] = "keyring.backends.null.Keyring"


def _register_helper(name: str) -> None:
    """Make a plain module next to this file importable as `import <name>` from any test.

    pytest's importlib mode puts no test folder on `sys.path`, and a helper that is also run as
    a script (`uv run python services/api/tests/<name>.py`) cannot live in this conftest.
    """
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module  # before running it: dataclasses look their module up there
    spec.loader.exec_module(module)


_register_helper("v0003_db")  # the v0003 database builder (migration tests, e2e upgrade seed)
_register_helper("hub_mirror")  # a local Hugging Face Hub (download tests, e2e)
_register_helper("local_fakes")  # the models folder, engines and hardware of local mode


@pytest.fixture(autouse=True)
def _isolated_env(monkeypatch: pytest.MonkeyPatch) -> None:
    """Tests never see the developer's VT_* variables."""
    for name in os.environ:
        if name.startswith("VT_"):
            monkeypatch.delenv(name)


@pytest.fixture
def master_key() -> MasterKey:
    return MasterKey(secrets.token_bytes(32), "environment", "VT_SECRET_KEY")


@pytest.fixture
def database(tmp_path: Path, master_key: MasterKey) -> Iterator[Database]:
    """A fresh encrypted database, migrated, in a temporary directory."""
    database = open_database(f"sqlite:///{tmp_path}/voice-tutor.db", master_key)
    yield database
    database.close()


@pytest.fixture
def learner_service(database: Database) -> LearnerService:
    """The real service over the encrypted database; defaults B1, Spanish."""
    return LearnerService(
        repository=SqlLearnerProfileRepository(database),
        environment=LearnerProfile(level="B1", explanations="native"),
        native_language="es",
    )


@pytest.fixture
def speech_defaults() -> SpeechSettings:
    """The speech settings when nothing is saved: the defaults of `VT_STT_MODEL`,
    `VT_STT_BACKEND`, `VT_STT_GPU_MODEL`, `VT_TTS_*` and `VT_MAX_TURN_S`."""
    return SpeechSettings(
        stt_model="Systran/faster-distil-whisper-small.en",
        stt_engine="openai",
        stt_gpu_model=DEFAULT_GPU_MODEL,
        tts_model="speaches-ai/Kokoro-82M-v1.0-ONNX",
        tts_voice="af_heart",
        tts_speed=0.95,
        max_turn_s=120,
    )
