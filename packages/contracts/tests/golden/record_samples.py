"""Record `samples.json`: pydantic's JSON form of every `vt_contracts` type, for
`packages/contracts/tests/serde_shapes.rs` and `schema_conformance.rs`.

Run from the repository root, then commit both files:

    uv run python packages/contracts/tests/golden/record_samples.py

Keys are the OpenAPI component names: every model, the WebSocket unions (`ClientEvent`,
`ServerEvent`, one sample per event) and every `Literal` alias (all its values). Each value is
a list of `model_dump(mode="json")` results, in pydantic's field order. The recorder checks its
own coverage: every type has samples, every optional field is sampled both null and set, and
every value of an inline `Literal` field appears.
"""

import importlib
import inspect
import json
import types
import typing
from collections.abc import Iterator
from datetime import UTC, datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Literal

from pydantic import BaseModel

from vt_contracts.health import HealthResponse
from vt_contracts.learner import LearnerProfile, LearnerProfileView
from vt_contracts.library import (
    CheckRequest,
    Dashboard,
    ExerciseItemView,
    ExerciseStats,
    FileWrite,
    FolderListing,
    GoalView,
    LibraryConflict,
    LibraryFile,
    LibraryTree,
    MistakeView,
    MoveRequest,
    MoveResult,
    NewFolder,
    Protection,
    RecentNote,
    SearchResult,
    SearchResults,
    SearchSnippet,
    TrashResult,
    TreeEntry,
)
from vt_contracts.llm import (
    ConnectionTestResult,
    LlmSettingsView,
    ModelList,
    ProblemDetail,
    ProviderConnection,
    ProviderCreate,
    ProviderInfo,
    ProviderInUse,
    ProviderUpdate,
    RegisteredProviderView,
    TaskInput,
    TaskTestRequest,
    TaskView,
    ValidationIssue,
    ValidationProblem,
)
from vt_contracts.local import (
    ChatRecommendation,
    EngineStatus,
    GpuInfo,
    LocalChatModel,
    LocalChatModels,
    SetupChoice,
    SetupItem,
    SetupState,
    SystemReport,
)
from vt_contracts.notebook import (
    FailedRequestView,
    MaterialRequest,
    NotebookSettings,
    NotebookView,
)
from vt_contracts.speech import (
    DownloadProgress,
    DownloadRequest,
    ModelStatus,
    SpeechEngineState,
    SpeechModel,
    SpeechModels,
    SpeechSettings,
    SpeechSettingsView,
    SpeechStatus,
    Voice,
    VoicePreview,
)
from vt_contracts.ws import (
    CLIENT_EVENT,
    SERVER_EVENT,
    AssistantAudioDone,
    AssistantAudioStarted,
    AssistantTextDelta,
    AssistantTextDone,
    Correction,
    CorrectionItem,
    ErrorEvent,
    InputCommit,
    InputInterrupt,
    InputText,
    SessionEnd,
    SessionReady,
    SessionStart,
    SessionUpdate,
    TranscriptFinal,
    TurnMetrics,
)

OUTPUT = Path(__file__).with_name("samples.json")
MODULES = ("health", "audio", "learner", "llm", "speech", "local", "notebook", "library", "ws")

# ---------------------------------------------------------------- timestamps
# pydantic writes `Z` for a zero offset, and microseconds (6 digits) only when there are some.

UTC_WHOLE = datetime(2026, 12, 10, 14, 24, 0, tzinfo=UTC)
UTC_MICROS = datetime(2026, 12, 10, 14, 24, 0, 123456, tzinfo=UTC)
UTC_MILLIS = datetime(2026, 11, 30, 23, 59, 59, 120000, tzinfo=UTC)
PLUS_ONE = datetime(2026, 12, 9, 8, 5, 7, 500, tzinfo=timezone(timedelta(hours=1)))
MINUS_330 = datetime(2026, 3, 1, 9, 5, 7, tzinfo=timezone(-timedelta(hours=3, minutes=30)))
PLUS_545 = datetime(2026, 6, 15, 0, 0, 0, 999999, tzinfo=timezone(timedelta(hours=5, minutes=45)))
ZERO_OFFSET = datetime(2026, 1, 1, 0, 0, 0, tzinfo=timezone(timedelta(0)))
MINUS_HALF_HOUR_ONE_MICRO = datetime(
    2026, 1, 1, 0, 0, 0, 1, tzinfo=timezone(-timedelta(minutes=30))
)
MINUS_930 = datetime(2026, 1, 1, tzinfo=timezone(-timedelta(hours=9, minutes=30)))
PLUS_14 = datetime(2026, 1, 1, tzinfo=timezone(timedelta(hours=14)))
MINUS_12 = datetime(2026, 1, 1, tzinfo=timezone(-timedelta(hours=12)))
UTC_TEN_MICROS = datetime(2026, 1, 1, 0, 0, 0, 10, tzinfo=UTC)
YEAR_999 = datetime(999, 1, 1, tzinfo=UTC)
LEAP_DAY_PLUS_ONE_MINUTE = datetime(
    2024, 2, 29, 23, 59, 59, 999999, tzinfo=timezone(timedelta(minutes=1))
)

# ---------------------------------------------------------------- llm

OLLAMA_PRESET = ProviderInfo(
    kind="ollama",
    label="Ollama",
    description="Models on this computer or your network.",
    protocol="ollama",
    default_base_url="http://localhost:11434/v1",
    base_url_hint="http://localhost:11434/v1",
    api_key="optional",
    api_key_url=None,
    suggested_model="",
)
OPENAI_PRESET = ProviderInfo(
    kind="openai",
    label="OpenAI",
    description="GPT models through OpenAI's API.",
    protocol="openai",
    default_base_url="https://api.openai.com/v1",
    base_url_hint="https://api.openai.com/v1",
    api_key="required",
    api_key_url="https://platform.openai.com/api-keys",
    suggested_model="gpt-4o-mini",
)
CUSTOM_ANTHROPIC_PRESET = ProviderInfo(
    kind="anthropic_compatible",
    label="Anthropic-compatible",
    description="Any server that speaks the Messages API.",
    protocol="anthropic",
    default_base_url="",
    base_url_hint="https://example.com",
    api_key="optional",
    api_key_url=None,
    suggested_model="",
)
ENVIRONMENT_PROVIDER = RegisteredProviderView(
    id="environment",
    name="Ollama Cloud",
    kind="ollama_cloud",
    base_url="https://ollama.com/v1",
    api_key_set=True,
    api_key_hint=None,
    from_environment=True,
)
SAVED_PROVIDER = RegisteredProviderView(
    id="0f8fad5bd9cb469fa16570867728950e",
    name="Work — OpenAI",
    kind="openai",
    base_url="https://api.openai.com/v1",
    api_key_set=True,
    api_key_hint="…a1b2",
    from_environment=False,
)
KEYLESS_PROVIDER = RegisteredProviderView(
    id="c2b1",
    name="Gemini",
    kind="gemini",
    base_url="https://generativelanguage.googleapis.com/v1beta/openai",
    api_key_set=False,
    api_key_hint=None,
    from_environment=False,
)
TASKS_ON_ENVIRONMENT = [
    TaskView(
        task="conversation",
        provider_id="environment",
        model="gpt-oss:120b",
        same_as_conversation=False,
    ),
    TaskView(task="corrections", provider_id=None, model=None, same_as_conversation=True),
    TaskView(task="notes", provider_id=None, model=None, same_as_conversation=True),
    TaskView(task="material", provider_id=None, model=None, same_as_conversation=True),
]
TASKS_SAVED = [
    TASKS_ON_ENVIRONMENT[0],
    TaskView(
        task="corrections",
        provider_id="0f8fad5bd9cb469fa16570867728950e",
        model="gpt-4o-mini",
        same_as_conversation=False,
    ),
    TaskView(
        task="notes",
        provider_id="c2b1",
        model="models/gemini-2.0-flash",
        same_as_conversation=False,
    ),
    TaskView(task="material", provider_id=None, model=None, same_as_conversation=True),
]

# ---------------------------------------------------------------- speech

RECOGNITION_READY = ModelStatus(
    base_url="http://localhost:8000/v1",
    model="Systran/faster-distil-whisper-small.en",
    reachable=True,
    model_ready=True,
)
VOICE_MISSING = ModelStatus(
    base_url="http://localhost:8880/v1",
    model="speaches-ai/Kokoro-82M-v1.0-ONNX",
    reachable=True,
    model_ready=False,
    detail="The voice model is not downloaded yet: download it in Settings → Speech.",
)
SERVER_DOWN = ModelStatus(
    base_url="http://localhost:8081",
    model="ggerganov/whisper.cpp/ggml-small.en-q8_0.bin",
    reachable=False,
    model_ready=False,
    detail="whisper.cpp does not answer at http://localhost:8081.",
)
SETTINGS_DEFAULT = SpeechSettings(
    stt_model="Systran/faster-distil-whisper-small.en",
    stt_engine="openai",
    stt_gpu_model="ggerganov/whisper.cpp/ggml-small.en-q8_0.bin",
    tts_model="speaches-ai/Kokoro-82M-v1.0-ONNX",
    tts_voice="af_heart",
    tts_speed=0.95,
    max_turn_s=120,
)
WHISPER_MODEL = SpeechModel(
    key="whisper-small-en",
    kind="recognition",
    engine="openai",
    model_id="Systran/faster-distil-whisper-small.en",
    label="Small (English)",
    hint="Fast on any computer.",
    approx_mb=486,
    english_only=True,
    state="installed",
    download=None,
    default=True,
    selected=True,
    from_configuration=False,
    ms_per_audio_s=182.5,
)
WHISPERCPP_MODEL = SpeechModel(
    key="ggml-medium",
    kind="recognition",
    engine="whispercpp",
    model_id="ggerganov/whisper.cpp/ggml-medium-q5_0.bin",
    label="Medium (multilingual)",
    hint="Needs a GPU.",
    approx_mb=539,
    english_only=False,
    state="downloading",
    download=DownloadProgress(done_bytes=104857600, total_bytes=565240320),
    default=False,
    selected=False,
    from_configuration=False,
    ms_per_audio_s=None,
)
KOKORO_MODEL = SpeechModel(
    key="kokoro",
    kind="voice",
    engine="openai",
    model_id="speaches-ai/Kokoro-82M-v1.0-ONNX",
    label="Kokoro",
    hint="",
    approx_mb=326,
    english_only=True,
    state="available",
    download=None,
    default=True,
    selected=False,
    from_configuration=True,
    ms_per_audio_s=None,
)

# ---------------------------------------------------------------- local

GPU_DISCRETE = GpuInfo(
    name="NVIDIA GeForce RTX 4060", total_mb=8188, free_mb=7612, integrated=False
)
GPU_INTEGRATED = GpuInfo(
    name="Intel(R) Arc(TM) 140V GPU", total_mb=16384, free_mb=15000, integrated=True
)
ENGINES = [
    EngineStatus(engine="recognition", state="running"),
    EngineStatus(
        engine="router",
        state="failed",
        message="llama-server exited with code 1: see "
        "/home/learner/.local/share/voice-tutor/logs/router.log",
    ),
]
SETUP_ITEMS = [
    SetupItem(key="whisper-small-en", label="Speech recognition", approx_mb=264, state="done"),
    SetupItem(
        key="kokoro",
        label="Voice",
        approx_mb=330,
        state="downloading",
        done_bytes=52428800,
        total_bytes=346030080,
    ),
    SetupItem(key="chat-medium", label="Chat model", approx_mb=2490, state="waiting"),
    SetupItem(key="chat-large", label="Chat model", approx_mb=4920, state="needed"),
    SetupItem(
        key="chat-small",
        label="Chat model",
        approx_mb=1020,
        state="failed",
        done_bytes=1024,
        total_bytes=None,
        error="The download stopped: no connection to huggingface.co.",
    ),
]

# ---------------------------------------------------------------- library

ALLOWED = Protection()
PROTECTED = Protection(
    rename="The note-taker finds its exercises by this name.",
    delete="The note-taker keeps your goals here.",
)
FILE_ITEMS = [
    ExerciseItemView(id="past-simple-1-1", set=1, number=1, verdict="right"),
    ExerciseItemView(id="past-simple-1-2", set=1, number=2, verdict="wrong"),
    ExerciseItemView(id="past-simple-2-1", set=2, number=1, verdict=None),
]
FRONT_MATTER: dict[str, Any] = {
    "title": "Past simple",
    "tags": ["grammar", "verbs"],
    "created": "2026-12-01",
    "sessions": 3,
    "score": 0.75,
    "weight": 2.0,
    "delta": -2,
    "done": False,
    "reviewed": None,
    "nested": {"zeta": 1, "alpha": [1, 2.5, "x", None, True, {"k": "v"}], "empty": {}},
    "ñandú": "über",
}
EXERCISES_FILE = LibraryFile(
    path="exercises/past-simple.md",
    text="---\ntitle: Past simple\n---\n\n1. Yesterday I ___ (go) to the park.\n",
    version="1733840640123456789-512",
    title="Past simple",
    kind="exercises",
    properties=FRONT_MATTER,
    properties_error=None,
    items=FILE_ITEMS,
    checkable=1,
    checking=True,
    check_error=None,
    notes_pending=False,
    protection=PROTECTED,
)
BROKEN_FILE = LibraryFile(
    path="Mis notas/día 1.md",
    text="---\ntitle: [unclosed\n---\nHola\n",
    version="1733840640000000000-31",
    title="día 1",
    kind="note",
    properties=None,
    properties_error="The properties cannot be read: line 1, a list is not closed.",
    items=[],
    checkable=0,
    checking=False,
    check_error="The Notes model did not answer.",
    notes_pending=True,
    protection=ALLOWED,
)
EMPTY_PROPERTIES_FILE = LibraryFile(
    path="sessions/2026-12-10 14-24.md",
    text="",
    version="0-0",
    title="2026-12-10 14:24",
    kind="session",
    properties={},
    properties_error=None,
    items=[],
    checkable=0,
    checking=False,
    check_error=None,
    notes_pending=True,
    protection=PROTECTED,
)


def models() -> dict[str, list[BaseModel]]:
    """Representative instances of every model, keyed by its name."""
    instances: list[list[BaseModel]] = [
        # health
        [
            HealthResponse(status="ok", service="api", version="0.2.0"),
            HealthResponse(status="ok", service="pron", version="0.1.0"),
        ],
        # learner
        [
            LearnerProfile(level="B1", explanations="english"),
            LearnerProfile(level="C2", explanations="native"),
        ],
        [
            LearnerProfileView(
                level="A2", explanations="native", native_language="es", source="environment"
            ),
            LearnerProfileView(
                level="B2", explanations="english", native_language="pt", source="saved"
            ),
        ],
        # llm
        [OLLAMA_PRESET, OPENAI_PRESET, CUSTOM_ANTHROPIC_PRESET],
        [ENVIRONMENT_PROVIDER, SAVED_PROVIDER, KEYLESS_PROVIDER],
        [*TASKS_ON_ENVIRONMENT, *TASKS_SAVED[1:3]],
        [
            LlmSettingsView(
                source="environment", providers=[ENVIRONMENT_PROVIDER], tasks=TASKS_ON_ENVIRONMENT
            ),
            LlmSettingsView(
                source="saved",
                providers=[ENVIRONMENT_PROVIDER, SAVED_PROVIDER, KEYLESS_PROVIDER],
                tasks=TASKS_SAVED,
            ),
            LlmSettingsView(source="saved", providers=[], tasks=[]),
        ],
        [
            ProviderCreate(name="Ollama", kind="ollama", base_url="http://localhost:11434/v1"),
            ProviderCreate(
                name="Work", kind="openai", base_url="https://api.openai.com/v1", api_key="sk-x"
            ),
            ProviderCreate(
                name="Local", kind="openai_compatible", base_url="http://[::1]:8080", api_key=""
            ),
        ],
        [
            ProviderUpdate(name="Work", base_url="https://api.openai.com/v1"),
            ProviderUpdate(name="Work", base_url="https://api.openai.com/v1", api_key="sk-new"),
        ],
        [
            ProviderConnection(kind="anthropic", base_url="https://api.anthropic.com"),
            ProviderConnection(
                kind="ollama_cloud",
                base_url="https://ollama.com/v1",
                api_key="key-123",
                provider_id="0f8fad5bd9cb469fa16570867728950e",
            ),
        ],
        [
            TaskInput(provider_id="environment", model="llama3.2:3b"),
            TaskInput(same_as_conversation=True),
        ],
        [TaskTestRequest(provider_id="c2b1", model="models/gemini-2.0-flash")],
        [ModelList(models=["gpt-4o", "gpt-4o-mini", "o3"]), ModelList(models=[])],
        [
            ConnectionTestResult(ok=True, latency_ms=842, reply="Hello! Nice to meet you."),
            ConnectionTestResult(ok=False, error="Error code: 401 - invalid x-api-key"),
            ConnectionTestResult(ok=False),
        ],
        [ProblemDetail(detail="No provider with id abc.")],
        [
            ValidationIssue(loc=["body", "name"], msg="Field required", type="missing"),
            ValidationIssue(
                loc=["body", "items", 0, "x"],
                msg="Input should be a valid string",
                type="string_type",
            ),
            ValidationIssue(
                loc=[],
                msg="Value error, give both provider_id and model, or same_as_conversation",
                type="value_error",
            ),
        ],
        [
            ValidationProblem(
                detail=[
                    ValidationIssue(loc=["body", "kind"], msg="Field required", type="missing"),
                    ValidationIssue(
                        loc=["path", "task"],
                        msg="Input should be 'conversation', 'corrections', 'notes' or 'material'",
                        type="literal_error",
                    ),
                ]
            ),
            ValidationProblem(detail=[]),
        ],
        [
            ProviderInUse(
                detail="Work is used by Conversation, Notes and Material: choose another "
                "provider for them first.",
                tasks=["conversation", "notes", "material"],
            ),
            ProviderInUse(detail="In use.", tasks=["corrections"]),
        ],
        # speech
        [RECOGNITION_READY, VOICE_MISSING, SERVER_DOWN],
        [
            SpeechStatus(
                recognition=RECOGNITION_READY, recognition_engine="openai", synthesis=VOICE_MISSING
            ),
            SpeechStatus(
                recognition=SERVER_DOWN, recognition_engine="whispercpp", synthesis=VOICE_MISSING
            ),
        ],
        [
            SETTINGS_DEFAULT,
            SpeechSettings(
                stt_model="Systran/faster-whisper-medium",
                stt_engine="whispercpp",
                stt_gpu_model="ggerganov/whisper.cpp/ggml-medium-q5_0.bin",
                tts_model="speaches-ai/Kokoro-82M-v1.0-ONNX",
                tts_voice="bm_george",
                tts_speed=1.0,
                max_turn_s=300,
            ),
            SETTINGS_DEFAULT.model_copy(update={"tts_speed": 0.7, "max_turn_s": 30}),
        ],
        [
            SpeechSettingsView(**SETTINGS_DEFAULT.model_dump(), source="environment"),
            SpeechSettingsView(
                **SETTINGS_DEFAULT.model_dump() | {"tts_speed": 1.3, "stt_engine": "whispercpp"},
                source="saved",
                missing=["recognition", "voice"],
                pending=["Systran/faster-whisper-medium"],
            ),
        ],
        [
            DownloadProgress(done_bytes=0, total_bytes=None),
            DownloadProgress(done_bytes=104857600, total_bytes=565240320),
        ],
        [WHISPER_MODEL, WHISPERCPP_MODEL, KOKORO_MODEL],
        [
            SpeechEngineState(engine="openai", running=True, manageable=True),
            SpeechEngineState(engine="whispercpp", running=False, manageable=False),
        ],
        [
            SpeechModels(
                models=[WHISPER_MODEL, WHISPERCPP_MODEL, KOKORO_MODEL],
                recognition_manageable=True,
                voice_manageable=False,
                engines=[
                    SpeechEngineState(engine="openai", running=True, manageable=True),
                    SpeechEngineState(engine="whispercpp", running=False, manageable=False),
                ],
                last_error=None,
            ),
            SpeechModels(
                models=[],
                recognition_manageable=True,
                voice_manageable=True,
                engines=[SpeechEngineState(engine="whispercpp", running=True, manageable=True)],
                last_error="The download of ggml-medium failed: the disk is full.",
                mode="local",
            ),
        ],
        [
            Voice(id="af_heart", name="Heart", accent="american", gender="female"),
            Voice(id="bm_george", name="George", accent="british", gender="male"),
            Voice(id="custom", name="Custom", accent=None, gender=None),
        ],
        [DownloadRequest(), DownloadRequest(activate=True)],
        [
            VoicePreview(model="speaches-ai/Kokoro-82M-v1.0-ONNX", voice="af_heart", speed=0.95),
            VoicePreview(model="kokoro", voice="bf_emma", speed=1.3),
        ],
        # local
        [
            EngineStatus(engine="recognition", state="stopped"),
            EngineStatus(engine="router", state="starting"),
            *ENGINES,
        ],
        [GPU_DISCRETE, GPU_INTEGRATED],
        [
            ChatRecommendation(choice="local", tier="medium"),
            ChatRecommendation(choice="api", tier="small"),
            ChatRecommendation(choice="local", tier="large"),
        ],
        [
            SystemReport(
                gpus=[GPU_DISCRETE, GPU_INTEGRATED],
                ram_total_mb=31744,
                ram_available_mb=20480,
                disk_free_mb=120000,
                recommendation=ChatRecommendation(choice="local", tier="medium"),
                engines=ENGINES,
            ),
            SystemReport(
                gpus=[],
                ram_total_mb=8192,
                ram_available_mb=2048,
                disk_free_mb=5000,
                recommendation=ChatRecommendation(choice="api", tier="small"),
                engines=[],
            ),
        ],
        [*SETUP_ITEMS],
        [
            SetupState(
                voice_ready=False, chat_ready=False, ready=False, running=True, items=SETUP_ITEMS
            ),
            SetupState(voice_ready=True, chat_ready=True, ready=True, running=False, items=[]),
        ],
        [SetupChoice(chat="local", tier="small"), SetupChoice(chat="api")],
        [
            LocalChatModel(
                key="qwen3-4b",
                tier="small",
                label="Small",
                alias="local-small",
                approx_mb=2500,
                state="installed",
                in_use_by=["conversation", "corrections"],
            ),
            LocalChatModel(
                key="qwen3-8b",
                tier="medium",
                label="Medium",
                alias="local-medium",
                approx_mb=5000,
                state="downloading",
                done_bytes=1048576,
                total_bytes=5242880000,
            ),
            LocalChatModel(
                key="qwen3-14b",
                tier="large",
                label="Large",
                alias="local-large",
                approx_mb=9000,
                state="available",
            ),
        ],
        [
            LocalChatModels(
                models=[
                    LocalChatModel(
                        key="qwen3-4b",
                        tier="small",
                        label="Small",
                        alias="local-small",
                        approx_mb=2500,
                        state="installed",
                        in_use_by=["notes", "material"],
                    )
                ]
            ),
            LocalChatModels(models=[], last_error="The download stopped: the disk is full."),
        ],
        # notebook
        [
            NotebookSettings(),
            NotebookSettings(folder="/home/learner/Notas de inglés/ñ", auto_material=True),
        ],
        [FailedRequestView(id="r-1", text="Exercises on phrasal verbs", error="No reply.")],
        [
            NotebookView(
                folder="/data/notes",
                folder_source="environment",
                auto_material=False,
                pending_notes=0,
                pending_requests=0,
                failed_requests=[],
                last_error=None,
                state_rebuilt=False,
            ),
            NotebookView(
                folder="C:\\Users\\Learner\\Documents\\Notas",
                folder_source="saved",
                auto_material=True,
                pending_notes=2,
                pending_requests=1,
                failed_requests=[
                    FailedRequestView(
                        id="r-1", text="Exercises on phrasal verbs", error="No reply."
                    ),
                    FailedRequestView(id="r-2", text="A guide to articles", error="Timeout."),
                ],
                last_error="The folder cannot be written: permission denied.",
                state_rebuilt=True,
            ),
        ],
        [MaterialRequest(text="Exercises on the present perfect, please")],
        # library
        [ALLOWED, PROTECTED, Protection(rename="Protected.")],
        [
            TreeEntry(path="sessions", kind="folder", modified=None, protection=PROTECTED),
            TreeEntry(
                path="sessions/2026-12-10 14-24.md",
                kind="file",
                modified=UTC_MICROS,
                protection=ALLOWED,
            ),
            TreeEntry(path="progress.md", kind="file", modified=UTC_WHOLE, protection=PROTECTED),
            TreeEntry(
                path="Mis notas/día 1.md", kind="file", modified=PLUS_ONE, protection=ALLOWED
            ),
        ],
        [
            LibraryTree(
                entries=[
                    TreeEntry(path="exercises", kind="folder", modified=None, protection=PROTECTED),
                    TreeEntry(
                        path="exercises/past-simple.md",
                        kind="file",
                        modified=UTC_MILLIS,
                        protection=PROTECTED,
                    ),
                ]
            ),
            LibraryTree(entries=[]),
        ],
        [*FILE_ITEMS],
        [EXERCISES_FILE, BROKEN_FILE, EMPTY_PROPERTIES_FILE],
        [
            FileWrite(path="notes/new.md", text="# New\n", version=None),
            FileWrite(path="exercises/past-simple.md", text="", version="1733840640123456789-512"),
        ],
        [LibraryConflict(current=None), LibraryConflict(current=EXERCISES_FILE)],
        [NewFolder(path="Mis notas/Gramática")],
        [MoveRequest(source="notes/old.md", target="notes/new name.md")],
        [MoveResult(path="notes/new name.md")],
        [TrashResult(trashed_to=".trash/2026-12-10T14-24-00/old.md")],
        [
            SearchSnippet(before="Yesterday I ", match="went", after=" to the park."),
            SearchSnippet(before="", match="Went", after=""),
        ],
        [
            SearchResult(
                path="sessions/2026-12-10 14-24.md",
                title="2026-12-10 14:24",
                name_match=False,
                snippets=[
                    SearchSnippet(before="Yesterday I ", match="went", after=" to the park.")
                ],
            ),
            SearchResult(path="went.md", title="went", name_match=True, snippets=[]),
        ],
        [
            SearchResults(
                results=[SearchResult(path="went.md", title="went", name_match=True, snippets=[])]
            ),
            SearchResults(results=[]),
        ],
        [ExerciseStats(judged=12, right=9, to_do=3), ExerciseStats(judged=0, right=0, to_do=0)],
        [GoalView(id="g1", title="Order food in a restaurant"), GoalView(id=None, title="Travel")],
        [
            MistakeView(
                key="past-simple",
                label="Past simple of irregular verbs",
                sessions=3,
                exercises_path="exercises/past-simple.md",
            ),
            MistakeView(key="articles", label="Articles", sessions=1, exercises_path=None),
        ],
        [
            RecentNote(path="sessions/a.md", kind="session", title="a", modified=UTC_MICROS),
            RecentNote(path="exercises/b.md", kind="exercises", title="b", modified=MINUS_330),
            RecentNote(path="guides/c.md", kind="guide", title="c", modified=PLUS_545),
            RecentNote(path="progress.md", kind="progress", title="Progress", modified=ZERO_OFFSET),
            RecentNote(path="d.md", kind="note", title="d", modified=UTC_MILLIS),
            RecentNote(path="t0.md", kind="note", title="t", modified=MINUS_HALF_HOUR_ONE_MICRO),
            RecentNote(path="t1.md", kind="note", title="t", modified=MINUS_930),
            RecentNote(path="t2.md", kind="note", title="t", modified=PLUS_14),
            RecentNote(path="t3.md", kind="note", title="t", modified=MINUS_12),
            RecentNote(path="t4.md", kind="note", title="t", modified=UTC_TEN_MICROS),
            RecentNote(path="t5.md", kind="note", title="t", modified=YEAR_999),
            RecentNote(path="t6.md", kind="note", title="t", modified=LEAP_DAY_PLUS_ONE_MINUTE),
        ],
        [
            Dashboard(
                streak_days=4,
                practised_today=True,
                week_sessions=5,
                week_minutes=73,
                exercises=ExerciseStats(judged=12, right=9, to_do=3),
                goals=[GoalView(id="g1", title="Order food in a restaurant")],
                goals_error=None,
                mistakes=[
                    MistakeView(key="articles", label="Articles", sessions=1, exercises_path=None)
                ],
                recent=[
                    RecentNote(path="sessions/a.md", kind="session", title="a", modified=PLUS_ONE)
                ],
            ),
            Dashboard(
                streak_days=0,
                practised_today=False,
                week_sessions=0,
                week_minutes=0,
                exercises=ExerciseStats(judged=0, right=0, to_do=0),
                goals=[],
                goals_error="progress.md cannot be read: the goals table has no header.",
                mistakes=[],
                recent=[],
            ),
        ],
        [CheckRequest(path="exercises/past-simple.md")],
        [
            FolderListing(path="/", parent=None, folders=["home", "data"]),
            FolderListing(path="/home/learner/Notas de inglés", parent="/home/learner", folders=[]),
        ],
    ]
    keyed: dict[str, list[BaseModel]] = {}
    for samples in instances:
        name = type(samples[0]).__name__
        assert all(type(sample).__name__ == name for sample in samples), name
        assert name not in keyed, f"{name} sampled twice"
        keyed[name] = samples
    return keyed


def client_events() -> dict[str, list[BaseModel]]:
    return {
        "SessionStart": [SessionStart(), SessionStart(topic="Travel plans ✈", speak=True)],
        "SessionUpdate": [SessionUpdate(speak=True), SessionUpdate(speak=False)],
        "InputText": [InputText(text="I goed to the park yesterday."), InputText(text="¿Qué?")],
        "InputCommit": [InputCommit()],
        "InputInterrupt": [InputInterrupt()],
        "SessionEnd": [SessionEnd()],
    }


def server_events() -> dict[str, list[BaseModel]]:
    items = [
        CorrectionItem(
            original="I goed",
            suggestion="I went",
            kind="grammar",
            explanation="«go» is irregular: its past simple is «went».",
        ),
        CorrectionItem(original="park", suggestion="the park", kind="vocabulary", explanation=""),
    ]
    return {
        "SessionReady": [SessionReady(level="B1", provider="Ollama Cloud", model="gpt-oss:120b")],
        "TranscriptFinal": [
            TranscriptFinal(turn_id="t1", text="I goed to the park.", source="text"),
            TranscriptFinal(turn_id="t2", text="hello", source="voice", stt_ms=412, cut=True),
        ],
        "AssistantTextDelta": [AssistantTextDelta(turn_id="t1", text="Oh, ")],
        "AssistantTextDone": [
            AssistantTextDone(turn_id="t1", text="Oh, nice! Which park?"),
            AssistantTextDone(turn_id="t2", text="Oh,", interrupted=True),
        ],
        "AssistantAudioStarted": [AssistantAudioStarted(turn_id="t1", sample_rate=24000)],
        "AssistantAudioDone": [
            AssistantAudioDone(turn_id="t1"),
            AssistantAudioDone(turn_id="t2", interrupted=True),
        ],
        "CorrectionItem": [
            *items,
            CorrectionItem(
                original="recieve", suggestion="receive", kind="spelling", explanation="i before e."
            ),
            CorrectionItem(
                original="I am agree",
                suggestion="I agree",
                kind="naturalness",
                explanation="«agree» is a verb.",
            ),
        ],
        "Correction": [
            Correction(turn_id="t1", corrected="I went to the park.", items=items, latency_ms=950),
            Correction(turn_id="t2", corrected="hello", items=[], latency_ms=0),
        ],
        "TurnMetrics": [
            TurnMetrics(turn_id="t1", first_token_ms=None, reply_ms=12),
            TurnMetrics(turn_id="t2", first_token_ms=310, reply_ms=1800, first_audio_ms=640),
        ],
        "ErrorEvent": [
            ErrorEvent(code="bad_event", message="Unknown event type.", retryable=False),
            ErrorEvent(code="not_started", message="Send session.start first.", retryable=False),
            ErrorEvent(code="llm_failed", message="Error code: 429", retryable=True),
            ErrorEvent(code="stt_failed", message="Speech recognition failed.", retryable=True),
            ErrorEvent(code="tts_failed", message="The voice failed.", retryable=True),
            ErrorEvent(code="no_speech", message="No speech heard.", retryable=True),
            ErrorEvent(code="audio_too_short", message="Too short.", retryable=True),
            ErrorEvent(code="speech_model_missing", message="Download it.", retryable=False),
            ErrorEvent(code="speech_engine_unavailable", message="Not running.", retryable=False),
            ErrorEvent(code="corrections_failed", message="No corrections.", retryable=True),
        ],
    }


# ---------------------------------------------------------------- coverage checks


def _public_types() -> Iterator[tuple[str, object]]:
    for module_name in MODULES:
        module = importlib.import_module(f"vt_contracts.{module_name}")
        for name, value in vars(module).items():
            defined_here = getattr(value, "__module__", None) == module.__name__
            if name.startswith("_") or not defined_here:
                continue
            if (inspect.isclass(value) and issubclass(value, BaseModel)) or isinstance(
                value, typing.TypeAliasType
            ):
                yield name, value


def _unwrap_optional(annotation: object) -> tuple[object, bool]:
    if isinstance(annotation, types.UnionType) or typing.get_origin(annotation) is typing.Union:
        args = typing.get_args(annotation)
        rest = [arg for arg in args if arg is not types.NoneType]
        if len(rest) == 1 and len(args) == 2:  # `X | None`
            return rest[0], True
    return annotation, False


def _inline_literal_values(annotation: object) -> tuple[object, ...]:
    while typing.get_origin(annotation) is typing.Annotated:
        annotation = typing.get_args(annotation)[0]
    if typing.get_origin(annotation) is Literal:
        return typing.get_args(annotation)
    return ()


def check_coverage(golden: dict[str, list[Any]], sampled: dict[str, list[BaseModel]]) -> None:
    problems: list[str] = []
    for name, _ in _public_types():
        if name not in golden:
            problems.append(f"{name}: no samples")
    for name, samples in sampled.items():
        dumps = golden[name]
        for field_name, field in type(samples[0]).model_fields.items():
            inner, optional = _unwrap_optional(field.annotation)
            seen = [dump[field_name] for dump in dumps]
            if optional and (None not in seen or all(item is None for item in seen)):
                problems.append(f"{name}.{field_name}: optional, not sampled both null and set")
            if field_name in {"type", "v"}:
                continue  # an event's discriminator and version: one value each
            missing = [v for v in _inline_literal_values(inner) if v not in seen]
            if missing:
                problems.append(f"{name}.{field_name}: values {missing} not sampled")
    assert not problems, "\n".join(problems)


def main() -> None:
    sampled = models() | client_events() | server_events()
    golden: dict[str, list[Any]] = {}
    for name, samples in sampled.items():
        dumps = [sample.model_dump(mode="json") for sample in samples]
        for sample, dump in zip(samples, dumps, strict=True):
            again = type(sample).model_validate(dump).model_dump(mode="json")
            assert again == dump, f"{name}: {dump} does not read back as itself"
        golden[name] = dumps
    golden["ClientEvent"] = [
        CLIENT_EVENT.dump_python(CLIENT_EVENT.validate_python(events[0].model_dump()), mode="json")
        for events in client_events().values()
    ]
    golden["ServerEvent"] = [
        SERVER_EVENT.dump_python(SERVER_EVENT.validate_python(events[0].model_dump()), mode="json")
        for name, events in server_events().items()
        if name != "CorrectionItem"  # a part of `Correction`, not an event
    ]
    for name, value in _public_types():
        if (
            isinstance(value, typing.TypeAliasType)
            and typing.get_origin(value.__value__) is Literal
        ):
            golden[name] = list(typing.get_args(value.__value__))
    check_coverage(golden, sampled)
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"{len(golden)} types, {sum(len(samples) for samples in golden.values())} samples")


if __name__ == "__main__":
    main()
