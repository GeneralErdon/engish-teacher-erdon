"""The api in local mode with the real engines, as the desktop app runs it (spec: "The process
tree", "The api: local mode", "How it gets built" → "Integration with real engines"; anti-goals:
"A process outlives the app", "A conversation's note is lost on exit").

`python -m vt_api` runs in a child process with its stdin a pipe, on a data folder under
"José Pérez" (Review Focus 1), with the pinned llama-server and whisper-server and small models:
base.en q8 for recognition, Kokoro, and SmolLM2 135M standing in for the small chat tier
(conftest.py, "The api in local mode").

Most tests share one api (`local_api`); those that kill it, close it or need a fresh data folder
start their own (`local_apps`). The lifetime tests have "lifetime" in their names: the Windows job
runs them with `-k lifetime`, so they use nothing POSIX-only.
"""

import array
import io
import subprocess
import sys
import time
import wave
from pathlib import Path
from typing import TYPE_CHECKING

import httpx2
import pytest

from vt_api.domain.local_models import LOCAL_CHAT
from vt_api.domain.speech import LOCAL_BASE_Q8, LOCAL_VOICE, entry_for

if TYPE_CHECKING:  # fixture types only: test modules do not import each other at run time
    from engines.conftest import LocalApi, LocalApps

BASE_Q8 = LOCAL_BASE_Q8.model_id
"""The recognition model after the first run (conftest.py)."""
BASE = "ggerganov/whisper.cpp/ggml-base.en.bin"
"""The other installed recognition model."""
CHAT_ALIAS = next(entry.alias for entry in LOCAL_CHAT if entry.tier == "small")
"""The small tier's name on the router, which SmolLM2 answers to."""
VOICE = {"model": LOCAL_VOICE.model_id, "voice": "af_heart", "speed": 1.0}
"""`POST /v1/speech/preview`: Kokoro on the router, the default voice."""
KOKORO_RATE_HZ = 24_000
MIC_RATE_HZ = 16_000
HEARD = "tutor"
"""A word of the preview's sentence ("Hi! I'm your English tutor. Shall we practise
together?") that whisper's base models hear."""
RESTART_S = 10.0
"""A killed engine runs again within this (plan, Task 9)."""
ENGINES_GONE_S = 5.0
"""Every engine ends within this after the api is killed (plan, Task 9)."""
POLL_S = 0.25


# ---------------------------------------------------------------- audio


def _samples(pcm: bytes) -> array.array[int]:
    """Signed 16-bit little-endian samples."""
    samples = array.array("h", pcm)
    if sys.byteorder == "big":
        samples.byteswap()
    return samples


def _wav(data: bytes) -> tuple[int, bytes]:
    """A mono PCM16 WAV file's rate and samples."""
    with wave.open(io.BytesIO(data)) as wav:
        assert wav.getnchannels() == 1, wav.getnchannels()
        assert wav.getsampwidth() == 2, wav.getsampwidth()
        return wav.getframerate(), wav.readframes(wav.getnframes())


def _to_mic(pcm: bytes, rate: int) -> bytes:
    """PCM16 at `rate`, resampled (linearly) to what the microphone sends: 16 kHz."""
    source = _samples(pcm)
    count = len(source) * MIC_RATE_HZ // rate
    step = rate / MIC_RATE_HZ
    out = array.array("h", [0] * count)
    for i in range(count):
        position = i * step
        j = int(position)
        fraction = position - j
        following = source[min(j + 1, len(source) - 1)]
        out[i] = round(source[j] * (1 - fraction) + following * fraction)
    if sys.byteorder == "big":
        out.byteswap()
    return out.tobytes()


def _tutor_speech(api: LocalApi) -> bytes:
    """The voice preview, Kokoro through the api: the tutor's sentence as a WAV at 24 kHz."""
    response = api.post("/v1/speech/preview", json=VOICE)
    assert response.status_code == httpx2.codes.OK, response.text
    return response.content


def _spoken_into_the_mic(api: LocalApi) -> bytes:
    rate, pcm = _wav(_tutor_speech(api))
    return _to_mic(pcm, rate)


def _heard(api: LocalApi, mic: bytes) -> str:
    """What the api transcribes of `mic`, said in a new conversation (whose start loads the
    chosen recognition model)."""
    with api.conversation() as talk:
        talk.say(mic)
        said, _ = talk.wait_for("transcript.final")
    assert said["source"] == "voice", said
    return str(said["text"])


def _wait_for_a_new_whisper(api: LocalApi, before: int, *, after: str) -> None:
    """whisper-server runs again, as a new process, within `RESTART_S` of `after`."""
    deadline = time.monotonic() + RESTART_S
    while True:
        pid = api.engine_pid("whisper-server")
        state = api.engine_states()["recognition"]
        if pid not in (None, before) and state["state"] == "running":
            return
        if time.monotonic() > deadline:
            pytest.fail(
                f"whisper-server is not running anew {RESTART_S:.0f} s after {after}: "
                f"{state}, pid {pid} (was {before})"
            )
        time.sleep(POLL_S)


def _whisper_model(api: LocalApi) -> tuple[str, Path]:
    """whisper-server's `-m` as the api gave it, and the folder whisper-server runs in, which a
    relative `-m` is read against (Linux: its command line and working folder in /proc)."""
    whisper = next(p for p in api.engines() if p.name == "whisper-server" and p.parent == api.pid)
    argument = whisper.argv[whisper.argv.index("-m") + 1]
    return argument, Path(f"/proc/{whisper.pid}/cwd").readlink()


@pytest.fixture(scope="module")
def mic_speech(local_api: LocalApi) -> bytes:
    return _spoken_into_the_mic(local_api)


# ---------------------------------------------------------------- one api, left running


def test_api_starts_both_engines(local_api: LocalApi) -> None:
    """After its first run, the api starts the router and whisper-server itself, and reports
    both running."""
    report = local_api.get("/v1/system")
    assert report.status_code == httpx2.codes.OK, report.text
    engines = {engine["engine"]: engine for engine in report.json()["engines"]}
    assert engines == {
        "router": {"engine": "router", "state": "running", "message": None},
        "recognition": {"engine": "recognition", "state": "running", "message": None},
    }
    started = sorted(p.name for p in local_api.engines() if p.parent == local_api.pid)
    assert started == ["llama-server", "whisper-server"]
    setup = local_api.get("/v1/setup").json()
    assert setup["ready"], setup
    assert setup["items"] == [], setup


def test_real_transcription(local_api: LocalApi, mic_speech: bytes) -> None:
    """Kokoro's voice, sent as the microphone sends it over `/ws/session`, is transcribed by
    whisper-server."""
    assert HEARD in _heard(local_api, mic_speech).lower()


def test_real_kokoro_speech_streams_pcm(local_api: LocalApi) -> None:
    """The voice preview is a WAV at 24 kHz; and a spoken reply streams to the app as PCM at
    24 kHz, in more than one piece."""
    preview = local_api.post("/v1/speech/preview", json=VOICE)
    assert preview.status_code == httpx2.codes.OK, preview.text
    assert preview.headers["content-type"] == "audio/wav"
    rate, pcm = _wav(preview.content)
    assert rate == KOKORO_RATE_HZ
    seconds = len(pcm) / 2 / rate
    assert 1.5 < seconds < 15, f"{seconds:.2f} s for the preview's sentence"
    assert max(abs(sample) for sample in _samples(pcm)) > 1000, "silence"

    with local_api.conversation(speak=True) as talk:
        talk.send("input.text", text="Hello! How are you today?")
        started, _ = talk.wait_for("assistant.audio.started")
        _, frames = talk.wait_for("assistant.audio.done")

    assert started["sample_rate"] == KOKORO_RATE_HZ, started
    assert len(frames) >= 2, f"the reply's voice came in {len(frames)} piece(s)"
    voice = b"".join(frames)
    assert len(voice) % 2 == 0  # whole 16-bit samples
    assert max(abs(sample) for sample in _samples(voice)) > 1000, "silence"


def test_chat_reply_through_the_router(local_api: LocalApi) -> None:
    """The "This computer" provider lists the installed tier (not Kokoro, which shares its
    router) and answers through the router."""
    settings = local_api.get("/v1/llm/settings").json()
    this_computer = settings["providers"][0]
    assert this_computer["name"] == "This computer", settings
    assert this_computer["id"] == "environment", settings
    models = local_api.get(f"/v1/llm/providers/{this_computer['id']}/models")
    assert models.status_code == httpx2.codes.OK, models.text
    assert models.json()["models"] == [CHAT_ALIAS]

    result = local_api.post(
        "/v1/llm/test", json={"provider_id": this_computer["id"], "model": CHAT_ALIAS}
    )

    assert result.status_code == httpx2.codes.OK, result.text
    body = result.json()
    assert body["ok"], body
    assert body["reply"].strip(), body


def test_model_switch(local_api: LocalApi, mic_speech: bytes) -> None:
    """Recognition switches between the two installed models through the speech settings
    (base.en ↔ base.en q8): whisper-server restarts on the chosen file, and the next
    conversation transcribes with it."""
    try:
        for model_id in (BASE, BASE_Q8):
            before = local_api.engine_pid("whisper-server")
            assert before is not None

            local_api.choose_recognition(model_id)

            _wait_for_a_new_whisper(local_api, before, after=f"choosing {model_id}")
            if sys.platform == "linux":  # the command line is in /proc
                argument, _ = _whisper_model(local_api)
                assert Path(argument).name == Path(model_id).name, argument
            heard = _heard(local_api, mic_speech)
            assert HEARD in heard.lower(), (model_id, heard)
    finally:
        local_api.choose_recognition(BASE_Q8)


def test_engine_killed_is_restarted(local_api: LocalApi) -> None:
    """whisper-server crashes: the api starts it again, and recognition answers."""
    killed = local_api.engine_pid("whisper-server")
    assert killed is not None

    local_api.kill_engine(killed)

    _wait_for_a_new_whisper(local_api, killed, after="it was killed")
    assert not local_api.is_running(killed)
    status = local_api.get("/v1/speech/status").json()
    assert status["recognition"]["reachable"], status


def test_paths_with_spaces_and_accents(local_api: LocalApi) -> None:
    """Review Focus 1: the data folder sits under "José Pérez", and the engines run on it (the
    tests above use them). The preset, the recognition model, the logs, the database and the key
    are all there."""
    data = local_api.data
    assert "José Pérez" in data.root.parts
    preset = (data.run / "models.ini").read_text(encoding="utf-8")
    paths = [
        Path(value.strip())
        for key, _, value in (line.partition("=") for line in preset.splitlines())
        if key.strip() in {"model", "mmproj"}
    ]
    assert len(paths) == 3, preset  # Kokoro, its mmproj, and the chat model
    for path in paths:
        assert path.is_relative_to(data.models), preset
        assert path.is_file(), path
    if sys.platform == "linux":  # the command line and working folder are in /proc
        # whisper-server.exe reads its arguments in the ANSI code page on Windows (the Task 9
        # ruling): it runs in the models folder, accents and all, and gets an ASCII `-m` there.
        argument, folder = _whisper_model(local_api)
        assert argument.isascii(), argument
        assert not Path(argument).is_absolute(), argument
        assert folder == data.models.resolve(), folder
        assert "José Pérez" in folder.parts
        assert (folder / argument).is_file(), folder / argument
    for log in ("api.log", "router.log", "recognition.log"):
        assert (data.logs / log).stat().st_size > 0, log
    assert data.database.is_file()
    assert data.secret_key.is_file()
    assert {e["state"] for e in local_api.engine_states().values()} == {"running"}


def test_no_unhandled_error_in_the_api_log(local_api: LocalApi) -> None:
    """Everything above (the last test on this api) went through without an unhandled
    exception: a killed engine is a warning, not a traceback."""
    log = (local_api.data.logs / "api.log").read_text(encoding="utf-8")
    errors = [line for line in log.splitlines() if " ERROR " in line or "Traceback" in line]
    assert not errors, local_api.log_text()


# ---------------------------------------------------------------- an api of the test's own


def test_choosing_an_installed_recognition_model_starts_whisper(local_apps: LocalApps) -> None:
    """A first launch: the default recognition model is not installed, so whisper-server does
    not run. The learner chooses an installed one (Settings → Voice): their next conversation
    transcribes with it, without restarting the app."""
    api = local_apps.fresh()
    api.wait_until_running("router")
    assert api.engine_states()["recognition"]["state"] == "stopped"
    mic = _spoken_into_the_mic(api)

    api.choose_recognition(BASE_Q8)

    assert HEARD in _heard(api, mic).lower()


def test_model_switch_survives_a_whisper_crash(local_apps: LocalApps) -> None:
    """The learner switches recognition to base.en, then uninstalls base.en q8, the model the
    api started whisper-server on (allowed: neither the default nor the chosen one).
    whisper-server then crashes: the api starts it again on the chosen model, not on the file
    that is gone."""
    api = local_apps.ready()
    mic = _spoken_into_the_mic(api)
    api.choose_recognition(BASE)
    base_q8 = entry_for(BASE_Q8)
    assert base_q8 is not None
    uninstalled = api.delete(f"/v1/speech/models/{base_q8.key}")
    assert uninstalled.status_code == httpx2.codes.NO_CONTENT, uninstalled.text
    killed = api.engine_pid("whisper-server")
    assert killed is not None

    api.kill_engine(killed)

    _wait_for_a_new_whisper(api, killed, after="it was killed")
    if sys.platform == "linux":  # the command line is in /proc
        argument, _ = _whisper_model(api)
        assert Path(argument).name == Path(BASE).name, argument
    assert HEARD in _heard(api, mic).lower()


def test_lifetime_api_killed_leaves_no_engine(local_apps: LocalApps) -> None:
    """The api crashes (SIGKILL on Linux, `TerminateProcess` on Windows) with both engines
    running and both of the router's models loaded: no engine outlives it, the router's model
    instances included."""
    api = local_apps.ready()
    chat = api.post("/v1/llm/test", json={"provider_id": "environment", "model": CHAT_ALIAS})
    assert chat.status_code == httpx2.codes.OK, chat.text
    assert chat.json()["ok"], chat.json()  # the chat model's instance runs
    _tutor_speech(api)  # and Kokoro's
    engines = api.engines()
    names = sorted(p.name for p in engines)
    assert names.count("whisper-server") == 1, engines
    assert names.count("llama-server") >= 3, f"the router and its two instances: {engines}"

    api.kill()

    api.process.wait(timeout=ENGINES_GONE_S)
    left = api.left_after([p.pid for p in engines], ENGINES_GONE_S)
    assert not left, (
        f"{sorted(left)} of {engines} still running {ENGINES_GONE_S:.0f} s after the api died"
    )


def test_lifetime_stdin_closed_exits_cleanly_and_writes_the_note(local_apps: LocalApps) -> None:
    """The app closes mid-turn: it closes the api's stdin right after the learner's message is
    acknowledged. The tutor is still replying, and the turn's correction has only just started
    (no answer to it can have come yet), so the conversation waits for it, up to its close grace,
    before it writes the note.

    The api writes the note, stops its engines and exits with 0 within the app's 15 s; and uvicorn
    never had to cancel the conversation (its graceful timeout outlasts the session's grace), so
    the note's save never raced the container's close."""
    api = local_apps.ready()
    typed = "Yesterday I goed to the park with my friends and we eated three sandwich."

    with api.conversation() as talk:
        talk.send("input.text", text=typed)
        talk.wait_for("transcript.final")
        answered = [
            event
            for event in talk.events
            if event["type"] == "correction" or event.get("code") == "corrections_failed"
        ]
        assert answered == [], "the correction ended before stdin closed: nothing to wait for"
        engines = api.engines()
        started = time.monotonic()
        try:
            returncode = api.close()
        except subprocess.TimeoutExpired:
            pytest.fail(f"the api still runs 15 s after its stdin closed:\n{api.log_text()}")
        took = time.monotonic() - started

    assert returncode == 0, f"exit status {returncode} after {took:.1f} s:\n{api.log_text()}"
    notes = sorted((api.data.notes / "sessions").glob("*.md"))
    assert len(notes) == 1, list(api.data.notes.rglob("*"))
    assert typed in notes[0].read_text(encoding="utf-8")
    assert not api.left_after([p.pid for p in engines], ENGINES_GONE_S), engines
    log = (api.data.logs / "api.log").read_text(encoding="utf-8")
    assert "timeout graceful shutdown exceeded" not in log, api.log_text()
