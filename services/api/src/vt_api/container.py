"""Dependency wiring: the only place where ports are bound to adapters."""

import asyncio
import logging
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
from pydantic import HttpUrl

from vt_api.adapters.chat_factory import SdkChatModelFactory
from vt_api.adapters.folder_browser import LocalFolderBrowser
from vt_api.adapters.local_folder import LocalFolderStore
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
from vt_api.adapters.whispercpp import WhisperCppSpeechToText
from vt_api.config import Settings
from vt_api.domain.llm import environment_config
from vt_api.domain.speech import single_file_repos
from vt_api.services.folder_cache import FolderCache
from vt_api.services.learner import LearnerService
from vt_api.services.library import LibraryService
from vt_api.services.llm import LlmService
from vt_api.services.notebook import NotebookService
from vt_api.services.notebook_worker import NotebookWorker
from vt_api.services.provider_gate import ProviderGate
from vt_api.services.speech import SpeechService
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


@asynccontextmanager
async def build_container(settings: Settings) -> AsyncIterator[Container]:
    """The production wiring; closes every connection pool on exit. Fails at startup if the
    database cannot be opened."""
    async with AsyncExitStack() as stack:
        database = await anyio.to_thread.run_sync(_open_database, settings)
        stack.callback(database.close)
        chat_models = SdkChatModelFactory(
            openai_http=openai.DefaultAsyncHttpxClient(),
            anthropic_http=anthropic.DefaultAsyncHttpxClient(),
        )
        stack.push_async_callback(chat_models.aclose)
        speech_http = openai.DefaultAsyncHttpxClient()
        stack.push_async_callback(speech_http.aclose)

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
        # Pushed last, so it runs first: a running download stops before the clients close.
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
        learner = LearnerService(
            repository=SqlLearnerProfileRepository(database),
            environment=LearnerProfile(
                level=settings.learner_level, explanations=settings.learner_explanations
            ),
            native_language=settings.learner_l1,
        )
        notebook, library = _notebook(settings, database, llm, learner)
        await notebook.start()
        stack.push_async_callback(notebook.aclose)
        yield Container(llm=llm, learner=learner, speech=speech, notebook=notebook, library=library)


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
