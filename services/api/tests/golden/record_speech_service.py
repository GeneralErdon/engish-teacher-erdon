"""Record `speech_service.json`: what the Python api's `SpeechService` makes of the saved settings,
the speech servers and the models folder, for `services/api/tests/speech_service.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_speech_service.py

The service runs over small in-memory fakes, written here as the Rust test writes its own
(`tests/speech_service_support/mod.rs`):
- `Server`: Speaches (both kinds, one instance), or the llama.cpp router in local mode. A Speaches
  that is `down` raises `UNREACHABLE` from `installed` and `voices`, and is not Speaches.
- `Files`: the models folder. `present` holds the complete models, `partial` the half-written ones
  (`incomplete()`). `snapshot_path` is `snapshots/<id>` for a present model.
- `Gpu`: whisper.cpp; `up` is whether it answers, `fails` whether `load` raises `LOAD_FAILED`.
  Its status is at `GPU_URL`, reachable and ready when it is up.
- `Stt` and `Tts`: the OpenAI-compatible adapters, whose status is always reachable and ready, at
  `STT_URL` and `TTS_URL`.
- `Repo`: the saved settings in memory, `None` until a save.
- `models_changed`: counts its runs.

`aliases` and `settings` come first. Model ids are written short: a string that is a model id, or
`snapshots/` and one, is written as its alias from `aliases` (`@small-q8`). Messages keep the ids
as the service wrote them. `settings` holds the settings the states name.

Each case builds a new service from its `state`:
- `mode`: `services` or `local`;
- `defaults`: the settings when nothing is saved, by their name in `settings`;
- `saved`: what the repository holds, by its name in `settings` (`null`: nothing);
- `speaches`: `null` when down, else the models it lists (services mode; `[]` in local mode,
  where the router stands in and lists nothing);
- `files`: `null` (no `VT_SPEECH_MODELS_DIR`), else `{present, partial}`;
- `gpu`: `null` (no GPU adapter), or `{up, fails}`.

The sections:
- `sessions` (services mode) and `local_sessions`: one call each, in this order, of `view()`,
  `status()`, `recognition_model()`, `for_session()`, then `transcribe(b"wav", 2.0,
  session.recognition)`. Recorded:
  - `view`: its `source`, `missing`, `pending` and `stt_gpu_model` (the other fields are the
    saved or default settings);
  - `status`: `[engine, recognition, synthesis]`, each status as `[base_url, model, reachable,
    model_ready]`;
  - `recognition_model`;
  - `session`: every field of the `SessionSpeech`, a `Recognition` as `[engine, model,
    server_model]` and the voice as `[model, voice, speed, sample_rate_hz]`;
  - `loaded`: the paths `for_session` asked the GPU to load;
  - `transcribed`: which adapter `transcribe` asked (`stt` or `gpu`) and the model it named;
  - `asked` (local mode only): the `is_speaches` and `installed` calls the router got.
- `saves` (services mode) and `local_saves`: each state with `outcomes`, one per change of
  `save_changes` (`local_save_changes`), in order. Each is one `save`, on a new service, of the
  change applied to the settings the service shows (the saved ones, else the defaults), as the UI
  sends them. The outcome is `{"error": [status, message]}`, or `{"missing": [...],
  "models_changed": n}`: the view's `missing` and how many times `models_changed` ran. A refused
  save leaves the repository as it was and never runs `models_changed`, and a saved one holds
  exactly what was sent, which the view echoes with `source` `saved` and no `pending` (all
  checked here).
"""

import asyncio
import json
from collections.abc import Collection
from pathlib import Path
from typing import Any

from vt_api.domain.llm import ProviderError
from vt_api.domain.speech import DEFAULT_GPU_MODEL, LOCAL_BASE_Q8, LOCAL_VOICE, SpeechSettingsError
from vt_api.services.speech import SpeechService
from vt_contracts.speech import ModelStatus, SpeechSettings, Voice

OUTPUT = Path(__file__).with_name("speech_service.json")

type Json = dict[str, Any]

WHISPER = "Systran/faster-distil-whisper-small.en"
SMALL = "Systran/faster-whisper-small.en"
TINY = "Systran/faster-whisper-tiny.en"
KOKORO = "speaches-ai/Kokoro-82M-v1.0-ONNX"
KOKORO_INT8 = "speaches-ai/Kokoro-82M-v1.0-ONNX-int8"
ALBA = "speaches-ai/piper-en_GB-alba-medium"
SMALL_Q8 = DEFAULT_GPU_MODEL
MEDIUM_Q5 = "ggerganov/whisper.cpp/ggml-medium.en-q5_0.bin"
TURBO_Q5 = "ggerganov/whisper.cpp/ggml-large-v3-turbo-q5_0.bin"
BASE_Q8 = LOCAL_BASE_Q8.model_id
LOCAL_KOKORO = LOCAL_VOICE.model_id

STT_URL = "http://localhost:8000/v1"
TTS_URL = "http://localhost:8001/v1"
GPU_URL = "http://localhost:8002/v1"
UNREACHABLE = ProviderError("connection", "Could not connect to http://localhost:8000.")
LOAD_FAILED = ProviderError("connection", "Could not connect to http://localhost:8002/v1.")

HEART = Voice(id="af_heart", name="Heart", accent="american", gender="female")
EMMA = Voice(id="bf_emma", name="Emma", accent="british", gender="female")
ALBA_VOICE = Voice(id="alba", name="Alba", accent="british", gender="female")
SPEACHES_VOICES = {KOKORO: [HEART, EMMA], KOKORO_INT8: [EMMA, HEART], ALBA: [ALBA_VOICE]}
ROUTER_VOICES = {LOCAL_KOKORO: [HEART, EMMA]}

DEFAULTS: dict[str, Any] = {
    "stt_model": WHISPER,
    "stt_engine": "openai",
    "stt_gpu_model": SMALL_Q8,
    "tts_model": KOKORO,
    "tts_voice": "af_heart",
    "tts_speed": 0.95,
    "max_turn_s": 120,
}
LOCAL_DEFAULTS: dict[str, Any] = DEFAULTS | {
    "stt_engine": "whispercpp",
    "tts_model": LOCAL_KOKORO,
}


def saved(stt_engine: str, stt_model: str, stt_gpu_model: str, tts: tuple[str, str]) -> Json:
    return {
        "stt_model": stt_model,
        "stt_engine": stt_engine,
        "stt_gpu_model": stt_gpu_model,
        "tts_model": tts[0],
        "tts_voice": tts[1],
        "tts_speed": 1.1,
        "max_turn_s": 180,
    }


SETTINGS: dict[str, Json] = {
    "defaults": DEFAULTS,
    "gpu-defaults": DEFAULTS | {"stt_engine": "whispercpp"},
    "local-defaults": LOCAL_DEFAULTS,
    "small-medium-alba": saved("openai", SMALL, MEDIUM_Q5, (ALBA, "alba")),
    "gpu-medium-emma": saved("whispercpp", WHISPER, MEDIUM_Q5, (KOKORO, "bf_emma")),
    "gpu-unset-alba": saved("whispercpp", SMALL, "", (ALBA, "alba")),
    "gpu-small-q8": saved("whispercpp", SMALL, SMALL_Q8, (KOKORO, "af_heart")),
    "gpu-turbo-alba": saved("whispercpp", WHISPER, TURBO_Q5, (ALBA, "alba")),
    "gpu-small-medium-alba": saved("whispercpp", SMALL, MEDIUM_Q5, (ALBA, "alba")),
    "local-base-emma": saved("whispercpp", WHISPER, BASE_Q8, (LOCAL_KOKORO, "bf_emma")),
    "local-unset": saved("whispercpp", WHISPER, "", (LOCAL_KOKORO, "af_heart")),
    "local-from-services": saved("openai", SMALL, MEDIUM_Q5, (KOKORO, "af_heart")),
}
"""The settings a state names as its `defaults` and `saved`."""

ALIASES: dict[str, str] = {
    "@whisper": WHISPER,
    "@small": SMALL,
    "@tiny": TINY,
    "@kokoro": KOKORO,
    "@kokoro-int8": KOKORO_INT8,
    "@alba": ALBA,
    "@small-q8": SMALL_Q8,
    "@medium-q5": MEDIUM_Q5,
    "@turbo-q5": TURBO_Q5,
    "@base-q8": BASE_Q8,
    "@local-kokoro": LOCAL_KOKORO,
}
"""Model ids, written short: a string that is a model id, or `snapshots/` and one, is written
with its alias. Messages keep the ids as the service wrote them."""
SHORT = {model_id: alias for alias, model_id in ALIASES.items()}


def short(value: Any) -> Any:
    if isinstance(value, str):
        if value in SHORT:
            return SHORT[value]
        folder, _, rest = value.partition("/")
        if folder == "snapshots" and rest in SHORT:
            return f"snapshots/{SHORT[rest]}"
        return value
    if isinstance(value, list):
        return [short(item) for item in value]
    if isinstance(value, dict):
        return {key: short(item) for key, item in value.items()}
    return value


class Server:
    def __init__(
        self, installed: set[str] | None, voices_of: dict[str, list[Voice]], *, router: bool
    ) -> None:
        self.models = installed
        self.voices_of = voices_of
        self.router = router
        self.asked: list[str] = []

    async def is_speaches(self) -> bool:
        self.asked.append("is_speaches")
        await asyncio.sleep(0)
        return not self.router and self.models is not None

    async def installed(self) -> set[str]:
        self.asked.append("installed")
        await asyncio.sleep(0)
        if self.router:
            return set()
        if self.models is None:
            raise UNREACHABLE
        return set(self.models)

    async def voices(self, model_id: str) -> list[Voice]:
        if not self.router and self.models is None:
            raise UNREACHABLE
        return self.voices_of.get(model_id, [])

    async def unload(self, model_id: str) -> None:
        raise AssertionError("not in these cases")


class Files:
    def __init__(self, present: Collection[str], partial: Collection[str]) -> None:
        self.models = set(present)
        self.partial = set(partial)

    def progress(self) -> None:
        return None

    async def download(self, model_id: str) -> None:
        raise AssertionError("not in these cases")

    async def cancel(self) -> None:
        raise AssertionError("not in these cases")

    async def delete(self, model_id: str) -> None:
        raise AssertionError("not in these cases")

    async def incomplete(self) -> set[str]:
        return set(self.partial)

    async def present(self, model_ids: Collection[str]) -> set[str]:
        return {model_id for model_id in model_ids if model_id in self.models}

    async def snapshot_path(self, model_id: str) -> str | None:
        return f"snapshots/{model_id}" if model_id in self.models else None

    async def snapshot_dir(self, model_id: str) -> str | None:
        whole = model_id.count("/") == 1
        return f"snapshots/{model_id}" if whole and model_id in self.models else None

    def cleanup(self) -> None:
        raise AssertionError("not in these cases")


class Gpu:
    def __init__(self, up: bool, fails: bool) -> None:
        self.up = up
        self.fails = fails
        self.loaded: list[str] = []
        self.asked: list[str] = []

    async def running(self) -> bool:
        await asyncio.sleep(0)
        return self.up

    async def load(self, model: str) -> None:
        self.loaded.append(model)
        if self.fails:
            raise LOAD_FAILED

    async def transcribe(self, wav: bytes, model: str, timeout_s: float) -> str:
        self.asked.append(model)
        return "gpu"

    async def status(self, model: str) -> ModelStatus:
        return ModelStatus(base_url=GPU_URL, model=model, reachable=self.up, model_ready=self.up)


class Stt:
    def __init__(self) -> None:
        self.asked: list[str] = []

    async def transcribe(self, wav: bytes, model: str, timeout_s: float) -> str:
        self.asked.append(model)
        return "stt"

    async def status(self, model: str) -> ModelStatus:
        return ModelStatus(base_url=STT_URL, model=model, reachable=True, model_ready=True)


class Tts:
    def synthesize(self, text: str, voice: object) -> Any:
        raise AssertionError("not in these cases")

    async def status(self, model: str) -> ModelStatus:
        return ModelStatus(base_url=TTS_URL, model=model, reachable=True, model_ready=True)


class Repo:
    def __init__(self, saved: Json | None) -> None:
        self.saved = None if saved is None else SpeechSettings.model_validate(saved)

    async def load(self) -> SpeechSettings | None:
        return self.saved

    async def save(self, settings: SpeechSettings) -> None:
        self.saved = settings


class Built:
    def __init__(self, state: Json) -> None:
        local = state["mode"] == "local"
        self.server = Server(
            None if state["speaches"] is None else set(state["speaches"]),
            ROUTER_VOICES if local else SPEACHES_VOICES,
            router=local,
        )
        files = state["files"]
        self.files = None if files is None else Files(files["present"], files["partial"])
        gpu = state["gpu"]
        self.gpu = None if gpu is None else Gpu(gpu["up"], gpu["fails"])
        self.stt = Stt()
        self.repo = Repo(None if state["saved"] is None else SETTINGS[state["saved"]])
        self.models_changed = 0

        async def models_changed() -> None:
            self.models_changed += 1

        self.service = SpeechService(
            repository=self.repo,
            stt=self.stt,
            tts=Tts(),
            recognition_server=self.server,
            voice_server=self.server,
            files=self.files,
            defaults=SpeechSettings.model_validate(SETTINGS[state["defaults"]]),
            gpu_stt=self.gpu,
            mode=state["mode"],
            models_changed=models_changed,
        )


def status_row(status: ModelStatus) -> list[Any]:
    assert status.detail is None
    return [status.base_url, status.model, status.reachable, status.model_ready]


def recognition_row(recognition: Any) -> list[str] | None:
    if recognition is None:
        return None
    return [recognition.engine, recognition.model, recognition.server_model]


async def session_case(state: Json) -> Json:
    built = Built(state)
    service = built.service
    view = await service.view()
    status = await service.status()
    recognition_model = await service.recognition_model()
    session = await service.for_session()
    loaded = list(built.gpu.loaded) if built.gpu is not None else []
    text = await service.transcribe(b"wav", 2.0, session.recognition)
    asked_model = (built.gpu.asked if built.gpu is not None and text == "gpu" else built.stt.asked)[
        -1
    ]
    voice = session.voice
    asked = {"asked": sorted(set(built.server.asked))} if state["mode"] == "local" else {}
    return {
        "state": state,
        "view": {
            "source": view.source,
            "missing": view.missing,
            "pending": view.pending,
            "stt_gpu_model": view.stt_gpu_model,
        },
        "status": [
            status.recognition_engine,
            status_row(status.recognition),
            status_row(status.synthesis),
        ],
        "recognition_model": recognition_model,
        "session": {
            "recognition": recognition_row(session.recognition),
            "voice": [voice.model, voice.voice, voice.speed, voice.sample_rate_hz],
            "max_turn_s": session.max_turn_s,
            "missing": list(session.missing),
            "fallback": recognition_row(session.fallback),
            "gpu_problem": session.gpu_problem,
            "gpu_model_label": session.gpu_model_label,
        },
        "loaded": loaded,
        "transcribed": [text, asked_model],
    } | asked


async def save_case(state: Json, change: Json) -> Json:
    built = Built(state)
    defaults = SETTINGS[state["defaults"]]
    shown = built.repo.saved.model_dump() if built.repo.saved is not None else defaults
    if built.repo.saved is not None and not shown["stt_gpu_model"]:
        shown = shown | {"stt_gpu_model": defaults["stt_gpu_model"]}
    sent = SpeechSettings.model_validate(shown | change)
    before = built.repo.saved
    try:
        view = await built.service.save(sent)
    except SpeechSettingsError as error:
        assert built.repo.saved == before
        assert built.models_changed == 0
        return {"error": [error.status, error.message]}
    else:
        assert built.repo.saved == sent
        assert view.model_dump(exclude={"source", "missing", "pending"}) == sent.model_dump()
        assert (view.source, view.pending) == ("saved", [])
        return {"missing": view.missing, "models_changed": built.models_changed}


def files_state(present: Collection[str] | None, partial: Collection[str] = ()) -> Json | None:
    if present is None:
        return None
    return {"present": sorted(present), "partial": sorted(partial)}


GPUS: list[Json | None] = [
    None,
    {"up": False, "fails": False},
    {"up": True, "fails": False},
    {"up": True, "fails": True},
]


def services_sessions() -> list[Json]:
    saved: list[tuple[str, str | None]] = [
        ("defaults", None),
        ("gpu-defaults", None),
        ("defaults", "small-medium-alba"),
        ("defaults", "gpu-medium-emma"),
        ("defaults", "gpu-unset-alba"),
        ("defaults", "gpu-small-q8"),
        ("defaults", "gpu-turbo-alba"),
    ]
    speaches: list[list[str] | None] = [
        None,
        [WHISPER, KOKORO],
        [WHISPER, KOKORO, SMALL],
        [WHISPER, KOKORO, SMALL, ALBA],
    ]
    files = [
        files_state(None),
        files_state([]),
        files_state([SMALL_Q8]),
        files_state([MEDIUM_Q5]),
        files_state([SMALL_Q8, MEDIUM_Q5]),
        files_state([SMALL_Q8, MEDIUM_Q5], partial=[SMALL]),
    ]
    return [
        {"mode": "services", "defaults": d, "saved": s, "speaches": sp, "files": f, "gpu": g}
        for d, s in saved
        for sp in speaches
        for f in files
        for g in GPUS
    ]


def local_sessions() -> list[Json]:
    saved: list[str | None] = [None, "local-base-emma", "local-unset", "local-from-services"]
    files = [
        files_state(None),
        files_state([]),
        files_state([SMALL_Q8]),
        files_state([BASE_Q8]),
        files_state([SMALL_Q8, LOCAL_KOKORO]),
        files_state([SMALL_Q8, BASE_Q8, LOCAL_KOKORO]),
        files_state([BASE_Q8, LOCAL_KOKORO]),
    ]
    return [
        {
            "mode": "local",
            "defaults": "local-defaults",
            "saved": s,
            "speaches": [],
            "files": f,
            "gpu": g,
        }
        for s in saved
        for f in files
        for g in GPUS
    ]


SAVE_CHANGES: list[Json] = [
    {},
    {"tts_speed": 1.2, "max_turn_s": 300},
    {"stt_model": SMALL},
    {"stt_model": TINY},
    {"stt_model": KOKORO},
    {"stt_model": "acme/whisper-custom.en"},
    {"stt_model": WHISPER},
    {"stt_engine": "whispercpp"},
    {"stt_engine": "openai"},
    {"stt_gpu_model": MEDIUM_Q5},
    {"stt_gpu_model": SMALL_Q8},
    {"stt_gpu_model": SMALL},
    {"stt_gpu_model": ""},
    {"tts_model": ALBA, "tts_voice": "alba"},
    {"tts_model": ALBA, "tts_voice": "af_heart"},
    {"tts_model": KOKORO_INT8, "tts_voice": "bf_emma"},
    {"tts_model": KOKORO, "tts_voice": "af_heart"},
    {"tts_model": "acme/voice", "tts_voice": "x"},
    {"tts_voice": "bf_emma"},
    {"tts_voice": "nobody's"},
    {"stt_engine": "whispercpp", "stt_model": TINY},
    {"stt_engine": "whispercpp", "tts_voice": "nobody"},
    {"stt_engine": "whispercpp", "stt_gpu_model": MEDIUM_Q5},
]

LOCAL_SAVE_CHANGES: list[Json] = [
    {},
    {"tts_speed": 1.2},
    {"stt_engine": "openai"},
    {"stt_gpu_model": BASE_Q8},
    {"stt_gpu_model": SMALL_Q8},
    {"stt_gpu_model": MEDIUM_Q5},
    {"stt_gpu_model": "acme/models/voice.gguf"},
    {"stt_gpu_model": ""},
    {"tts_voice": "bf_emma"},
    {"tts_voice": "nobody"},
    {"tts_model": KOKORO, "tts_voice": "af_heart"},
    {"stt_model": SMALL},
]


def services_save_states() -> list[Json]:
    speaches: list[list[str] | None] = [
        None,
        [WHISPER, KOKORO],
        [WHISPER, KOKORO, SMALL, ALBA, KOKORO_INT8],
    ]
    files = [
        files_state(None),
        files_state([SMALL_Q8]),
        files_state([SMALL_Q8, MEDIUM_Q5]),
        files_state([SMALL_Q8, MEDIUM_Q5], partial=[SMALL]),
    ]
    return [
        {
            "mode": "services",
            "defaults": "defaults",
            "saved": c,
            "speaches": sp,
            "files": f,
            "gpu": g,
        }
        for c in (None, "gpu-small-medium-alba")
        for sp in speaches
        for f in files
        for g in GPUS[:3]
    ]


def local_save_states() -> list[Json]:
    files = [
        files_state(None),
        files_state([SMALL_Q8, LOCAL_KOKORO]),
        files_state([SMALL_Q8, BASE_Q8, LOCAL_KOKORO]),
    ]
    return [
        {
            "mode": "local",
            "defaults": "local-defaults",
            "saved": c,
            "speaches": [],
            "files": f,
            "gpu": g,
        }
        for c in (None, "local-base-emma")
        for f in files
        for g in GPUS[:3]
    ]


async def saves(states: list[Json], changes: list[Json]) -> list[Json]:
    return [
        {"state": state, "outcomes": [await save_case(state, change) for change in changes]}
        for state in states
    ]


async def record() -> Json:
    return {
        "aliases": ALIASES,
        "settings": SETTINGS,
        "sessions": [await session_case(state) for state in services_sessions()],
        "local_sessions": [await session_case(state) for state in local_sessions()],
        "save_changes": SAVE_CHANGES,
        "saves": await saves(services_save_states(), SAVE_CHANGES),
        "local_save_changes": LOCAL_SAVE_CHANGES,
        "local_saves": await saves(local_save_states(), LOCAL_SAVE_CHANGES),
    }


def main() -> None:
    golden = asyncio.run(record())
    for name in ("aliases",):
        assert len(set(golden[name].values())) == len(golden[name])
    # Lists of cases one per line, the rest indented: the file stays small and its diffs readable.
    sections = []
    for name, value in golden.items():
        shown = value if name == "aliases" else short(value)
        if isinstance(shown, list):
            rows = ",\n".join("    " + json.dumps(row, ensure_ascii=False) for row in shown)
            sections.append(f'  "{name}": [\n{rows}\n  ]')
        else:
            body = json.dumps(shown, ensure_ascii=False, indent=2).replace("\n", "\n  ")
            sections.append(f'  "{name}": {body}')
    OUTPUT.write_text("{\n" + ",\n".join(sections) + "\n}\n", encoding="utf-8")


if __name__ == "__main__":
    main()
