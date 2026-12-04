"""Dependency wiring: the only place where ports are bound to adapters."""

import asyncio
import logging
import sys
from collections.abc import AsyncIterator
from contextlib import AsyncExitStack, asynccontextmanager
from dataclasses import dataclass
from datetime import datetime
from functools import partial
from uuid import uuid4

import anthropic
import anyio
import httpx2
import openai
from pydantic import HttpUrl, SecretStr

from vt_api.adapters.chat_factory import HidingChatModelFactory, SdkChatModelFactory
from vt_api.adapters.folder_browser import LocalFolderBrowser
from vt_api.adapters.llama_router import LlamaRouter
from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.adapters.local_processes import HttpHealthProbe, SubprocessLauncher, free_port
from vt_api.adapters.model_files import HfModelFiles
from vt_api.adapters.openai_stt import OpenAISpeechToText
from vt_api.adapters.openai_tts import OpenAITextToSpeech
from vt_api.adapters.secret_key import MasterKey, load_master_key, usable_keyring
from vt_api.adapters.speaches import SpeachesServer
from vt_api.adapters.sql.database import Database, open_database
from vt_api.adapters.sql.learner_profile import SqlLearnerProfileRepository
from vt_api.adapters.sql.llm_config import SqlLlmConfigRepository
from vt_api.adapters.sql.notebook_settings import SqlNotebookSettingsRepository
from vt_api.adapters.sql.speech_settings import SqlSpeechSettingsRepository
from vt_api.adapters.system_probe import LocalSystemProbe
from vt_api.adapters.whispercpp import WhisperCppSpeechToText
from vt_api.config import Settings
from vt_api.domain.engines import executable
from vt_api.domain.llm import environment_config
from vt_api.domain.local_models import LOCAL_CHAT, chat_single_file_repos
from vt_api.domain.speech import (
    DEFAULT_GPU_MODEL,
    KOKORO_ALIAS,
    LOCAL_VOICE,
    LOCAL_VOICE_SPEED_FACTOR,
    single_file_repos,
)
from vt_api.ports.engines import HealthProbe, ProcessLauncher
from vt_api.services.engines import (
    EngineSupervisor,
    EnsuredGpuSpeechToText,
    EnsuredTextToSpeech,
    local_engine_models,
)
from vt_api.services.folder_cache import FolderCache
from vt_api.services.learner import LearnerService
from vt_api.services.library import LibraryService
from vt_api.services.llm import LlmService
from vt_api.services.local_models import LocalModelsService
from vt_api.services.notebook import NotebookService
from vt_api.services.notebook_worker import NotebookWorker
from vt_api.services.provider_gate import ProviderGate
from vt_api.services.setup import SetupService
from vt_api.services.speech import SpeechService
from vt_api.services.system import SystemService
from vt_contracts.learner import LearnerProfile
from vt_contracts.speech import SpeechSettings

logger = logging.getLogger(__name__)

TTS_TIMEOUT_S = 30.0
"""Per read (the first sentence loads the voice model if the server unloaded it), and the
default for status calls; transcription sets its own."""


@dataclass(frozen=True, slots=True)
class Container:
    llm: LlmService
    learner: LearnerService
    speech: SpeechService
    notebook: NotebookService
    library: LibraryService
    engines: EngineSupervisor | None = None
    """Local mode's engines; None in Docker."""
    system: SystemService | None = None
    setup: SetupService | None = None
    local_models: LocalModelsService | None = None
    """Local mode's hardware report, first run and local chat models; None in Docker."""


def _open_database(settings: Settings) -> Database:
    """The master key, then the encrypted database. Blocking: files, D-Bus, SQLCipher."""
    secret = settings.secret_key.get_secret_value() if settings.secret_key else None
    master: MasterKey = load_master_key(
        environment=secret,
        key_file=settings.secret_key_file,
        keyring=usable_keyring() if settings.keyring else None,
    )
    database = open_database(settings.database_url, master)
    logger.info("Settings database ready; its key comes from %s", master.where)
    return database


@dataclass(frozen=True, slots=True)
class _Wired:
    speech: SpeechService
    llm: LlmService
    engines: EngineSupervisor | None = None
    system: SystemService | None = None
    setup: SetupService | None = None
    local_models: LocalModelsService | None = None


@asynccontextmanager
async def build_container(
    settings: Settings,
    *,
    launcher: ProcessLauncher | None = None,
    probe: HealthProbe | None = None,
) -> AsyncIterator[Container]:
    """The production wiring; closes every connection pool on exit. Fails at startup if the
    database cannot be opened. `launcher` and `probe` replace the engines' in tests."""
    if settings.local and settings.speech_models_dir is None:
        raise RuntimeError(
            "Local mode (VT_LOCAL_ENGINES_DIR) needs VT_SPEECH_MODELS_DIR, the app's models folder."
        )
    async with AsyncExitStack() as stack:
        database = await anyio.to_thread.run_sync(_open_database, settings)
        stack.callback(database.close)
        speech_http = openai.DefaultAsyncHttpxClient()
        stack.push_async_callback(speech_http.aclose)
        if settings.local:
            wired = await _local(settings, database, stack, launcher, probe)
        else:
            wired = await _services(settings, database, speech_http, stack)
        learner = LearnerService(
            repository=SqlLearnerProfileRepository(database),
            environment=LearnerProfile(
                level=settings.learner_level, explanations=settings.learner_explanations
            ),
            native_language=settings.learner_l1,
        )
        notebook, library = _notebook(settings, database, wired.llm, learner)
        await notebook.start()
        # Pushed last, so it runs first: the open conversation's note is written while the
        # engines (local mode) still run.
        stack.push_async_callback(notebook.aclose)
        yield Container(
            llm=wired.llm,
            learner=learner,
            speech=wired.speech,
            notebook=notebook,
            library=library,
            engines=wired.engines,
            system=wired.system,
            setup=wired.setup,
            local_models=wired.local_models,
        )


def _chat_factory(stack: AsyncExitStack, local_base_url: str | None = None) -> SdkChatModelFactory:
    chat_models = SdkChatModelFactory(
        openai_http=openai.DefaultAsyncHttpxClient(),
        anthropic_http=anthropic.DefaultAsyncHttpxClient(),
        local_base_url=local_base_url,
        # The loopback router, never through a proxy (with the router's key).
        local_http=openai.DefaultAsyncHttpxClient(trust_env=False) if local_base_url else None,
    )
    stack.push_async_callback(chat_models.aclose)
    return chat_models


async def _services(
    settings: Settings, database: Database, speech_http: httpx2.AsyncClient, stack: AsyncExitStack
) -> _Wired:
    """Docker, the client's backend and development: Speaches, whisper.cpp and the chat model
    are servers of their own."""
    chat_models = _chat_factory(stack)

    def speech_client(base_url: HttpUrl, timeout: float) -> openai.AsyncOpenAI:
        return openai.AsyncOpenAI(
            # Local Speaches needs no key; never let the SDK fall back to OPENAI_API_KEY.
            api_key="none",
            base_url=str(base_url),
            http_client=speech_http,
            timeout=timeout,
            max_retries=0,
        )

    stt = OpenAISpeechToText(speech_client(settings.stt_base_url, TTS_TIMEOUT_S))
    tts = OpenAITextToSpeech(speech_client(settings.tts_base_url, TTS_TIMEOUT_S))
    speaches_http = httpx2.AsyncClient(timeout=TTS_TIMEOUT_S)
    stack.push_async_callback(speaches_http.aclose)
    files = (
        await anyio.to_thread.run_sync(
            partial(
                HfModelFiles,
                settings.speech_models_dir,
                single_file_repos=single_file_repos(settings.stt_gpu_model),
            )
        )
        if settings.speech_models_dir is not None
        else None
    )
    speech = SpeechService(
        repository=SqlSpeechSettingsRepository(database),
        stt=stt,
        tts=tts,
        recognition_server=SpeachesServer(speaches_http, str(settings.stt_base_url)),
        voice_server=SpeachesServer(speaches_http, str(settings.tts_base_url)),
        files=files,
        defaults=SpeechSettings(
            stt_model=settings.stt_model,
            stt_engine=settings.stt_backend,
            stt_gpu_model=settings.stt_gpu_model,
            tts_model=settings.tts_model,
            tts_voice=settings.tts_voice,
            tts_speed=settings.tts_speed,
            max_turn_s=settings.max_turn_s,
        ),
        gpu_stt=WhisperCppSpeechToText(
            speaches_http, str(settings.stt_gpu_base_url), settings.stt_gpu_models_root
        ),
    )
    # A running download stops before the clients close.
    stack.push_async_callback(speech.aclose)
    environment = environment_config(
        kind=settings.llm_provider,
        base_url=str(settings.llm_base_url),
        model=settings.llm_model,
        api_key=settings.llm_api_key,
    )
    llm = LlmService(
        repository=SqlLlmConfigRepository(database),
        chat_models=chat_models,
        environment=environment,
    )
    return _Wired(speech=speech, llm=llm)


async def _local(
    settings: Settings,
    database: Database,
    stack: AsyncExitStack,
    launcher: ProcessLauncher | None,
    probe: HealthProbe | None,
) -> _Wired:
    """The all-in-one app: the api runs llama.cpp (the voice and the local chat models) and
    whisper.cpp itself, on loopback ports, and nothing else is asked."""
    models_dir = settings.speech_models_dir
    engines_dir = settings.local_engines_dir
    assert models_dir is not None  # noqa: S101 (checked by build_container)
    assert engines_dir is not None  # noqa: S101 (local mode)
    data_dir = models_dir.parent
    run_dir = data_dir / "run"
    engine_http = httpx2.AsyncClient(timeout=TTS_TIMEOUT_S, trust_env=False)  # never a proxy
    stack.push_async_callback(engine_http.aclose)
    files = await anyio.to_thread.run_sync(
        partial(
            HfModelFiles,
            models_dir,
            resume=True,
            isolated=True,
            single_file_repos=single_file_repos(DEFAULT_GPU_MODEL) | chat_single_file_repos(),
        )
    )
    if launcher is None:
        own = SubprocessLauncher(home=run_dir / "home")
        stack.callback(own.close)  # last of all: the job (Windows) ends whatever is left
        launcher = own
    speeches: list[SpeechService] = []

    async def recognition_model() -> str:
        return await speeches[0].recognition_model()

    supervisor = EngineSupervisor(
        engines_dir=engines_dir,
        run_dir=run_dir,
        log_dir=settings.log_dir or data_dir / "logs",
        models=lambda: local_engine_models(
            files=files, models_dir=models_dir, recognition_model=recognition_model
        ),
        launcher=launcher,
        probe=probe or HttpHealthProbe(engine_http),
        port=free_port,
        recognition_root=models_dir,  # whisper-server gets ASCII paths relative to it
    )
    # Pushed before the speech and notebook services, so it stops after them.
    stack.push_async_callback(supervisor.aclose)
    router_v1 = f"{supervisor.base_url('router')}/v1"
    router = LlamaRouter(engine_http, supervisor.base_url("router"), supervisor.router_key)
    router_http = openai.DefaultAsyncHttpxClient(trust_env=False)  # never a proxy
    stack.push_async_callback(router_http.aclose)
    voice = OpenAITextToSpeech(
        openai.AsyncOpenAI(
            api_key=supervisor.router_key,
            base_url=router_v1,
            http_client=router_http,
            timeout=TTS_TIMEOUT_S,
            max_retries=0,
        ),
        extra_body={"stream_format": "audio"},
        speed_factor=LOCAL_VOICE_SPEED_FACTOR,
        model_aliases={LOCAL_VOICE.model_id: KOKORO_ALIAS},
    )
    recognition = EnsuredGpuSpeechToText(
        # Relative to whisper-server's working folder, the models folder (see recognition_root).
        WhisperCppSpeechToText(engine_http, f"{supervisor.base_url('recognition')}/v1", "."),
        supervisor,
    )
    speech = SpeechService(
        repository=SqlSpeechSettingsRepository(database),
        stt=recognition,
        tts=EnsuredTextToSpeech(voice, supervisor),
        recognition_server=router,
        voice_server=router,
        files=files,
        defaults=SpeechSettings(
            stt_model=settings.stt_model,
            stt_engine="whispercpp",
            stt_gpu_model=DEFAULT_GPU_MODEL,
            tts_model=LOCAL_VOICE.model_id,
            tts_voice="af_heart",
            tts_speed=settings.tts_speed,
            max_turn_s=settings.max_turn_s,
        ),
        gpu_stt=recognition,
        mode="local",
        models_changed=supervisor.models_changed,
    )
    speeches.append(speech)
    stack.push_async_callback(speech.aclose)
    await supervisor.start()

    async def warm_up(alias: str) -> None:
        await supervisor.ensure("router")
        await router.load(alias)

    medium = next(entry for entry in LOCAL_CHAT if entry.tier == "medium")
    llm = LlmService(
        repository=SqlLlmConfigRepository(database),
        chat_models=HidingChatModelFactory(
            _chat_factory(stack, router_v1), router_v1, frozenset({KOKORO_ALIAS})
        ),
        environment=environment_config(
            kind="openai_compatible",
            base_url=router_v1,
            model=medium.alias,
            api_key=SecretStr(supervisor.router_key),
            name="This computer",
        ),
        warm_up=warm_up,
    )
    system = SystemService(
        LocalSystemProbe(executable(engines_dir, "llama", windows=sys.platform == "win32")),
        supervisor,
        models_dir,
    )
    setup = SetupService(files=files, llm=llm, speech=speech, supervisor=supervisor, system=system)
    stack.push_async_callback(setup.aclose)  # keeps a partial download to resume
    local_models = LocalModelsService(files=files, llm=llm, supervisor=supervisor)
    stack.push_async_callback(local_models.aclose)
    return _Wired(
        speech=speech,
        llm=llm,
        engines=supervisor,
        system=system,
        setup=setup,
        local_models=local_models,
    )


def _notebook(
    settings: Settings, database: Database, llm: LlmService, learner: LearnerService
) -> tuple[NotebookService, LibraryService]:
    """The learning folder: one gate, one `state.json` lock and one read cache, shared by the
    service (which saves conversations and queues requests), the note-taking worker and the
    library."""
    gate = ProviderGate()
    state_lock = asyncio.Lock()
    cache = FolderCache()
    repository = SqlNotebookSettingsRepository(database)

    async def auto_material() -> bool:
        saved = await repository.load()
        return bool(saved and saved.auto_material)

    worker = NotebookWorker(
        llm=llm,
        learner=learner,
        folders=LocalFolderStore,
        gate=gate,
        auto_material=auto_material,
        now=lambda: datetime.now().astimezone(),
        new_id=lambda: uuid4().hex,
        state_lock=state_lock,
        cache=cache,
    )
    notebook = NotebookService(
        repository=repository,
        folders=LocalFolderStore,
        default_folder=settings.notes_dir.expanduser().absolute(),
        worker=worker,
        gate=gate,
        state_lock=state_lock,
        cache=cache,
        browser=LocalFolderBrowser(),
    )
    return notebook, LibraryService(notebook=notebook, worker=worker, cache=cache)
