"""The engine contract that the all-in-one design depends on (spec, "To verify first").

These run the pinned builds. When one fails on them, the plan takes the fallback at once (Task 1,
step 5), and the ledger records the ruling:
- the router does not serve Kokoro: a dedicated `llama-server` for the voice;
- speech does not stream: one request per sentence, without `stream_format`.
"""

import array
import contextlib
import io
import shutil
import sys
import wave
from pathlib import Path
from typing import TYPE_CHECKING

import httpx2
import pytest

if TYPE_CHECKING:  # fixture types only: test modules do not import each other at run time
    from engines.conftest import Engine

KOKORO = "kokoro"
CHAT = "chat"
"""The router's aliases for its two models (the preset in conftest.py)."""
SPEECH = {
    "model": KOKORO,
    "voice": "af_heart",
    "input": "Hello there.",
    "response_format": "pcm",
    "stream_format": "audio",
}
WHOLE_SPEECH = {key: value for key, value in SPEECH.items() if key != "stream_format"}
"""The same request, answered in one piece."""
CHAT_REQUEST = {
    "model": CHAT,
    "messages": [{"role": "user", "content": "Say hello."}],
    "max_tokens": 16,
    "temperature": 0,
}
REQUEST_TIMEOUT_S = 300.0
"""The first request to a model loads it, and a CI runner speaks and transcribes on its CPU."""
INSTANCE_ROUTES = ("/v1/models", "/slots")
"""Two routes of a model instance that load nothing: its model, and its slots (whose prompts a
page could read)."""


def _media(content_type: str) -> tuple[str, dict[str, str]]:
    """`audio/pcm;rate=24000;bits=16` → `("audio/pcm", {"rate": "24000", "bits": "16"})`."""
    media_type, *parameters = (part.strip() for part in content_type.split(";"))
    pairs = (parameter.split("=", 1) for parameter in parameters if "=" in parameter)
    return media_type.lower(), {name.strip().lower(): value.strip() for name, value in pairs}


def _samples(pcm: bytes) -> array.array[int]:
    """Signed 16-bit little-endian samples."""
    samples = array.array("h", pcm)
    if sys.byteorder == "big":
        samples.byteswap()
    return samples


def _wav(pcm: bytes, rate: int) -> bytes:
    """Mono PCM16 in a WAV file, as the api sends recordings to whisper.cpp."""
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(rate)
        wav.writeframes(pcm)
    return buffer.getvalue()


def test_router_serves_kokoro_speech(router: Engine) -> None:
    """The router hands `/v1/audio/speech` to Kokoro by the request's `model`, and the answer
    streams: raw PCM16 at 24 kHz, as the Content-Type says, in more than one piece."""
    with (
        httpx2.Client(timeout=REQUEST_TIMEOUT_S) as client,
        client.stream(
            "POST", f"{router.base_url}/v1/audio/speech", json=SPEECH, headers=router.auth
        ) as response,
    ):
        assert response.status_code == httpx2.codes.OK, response.read()
        content_type = response.headers["content-type"]
        chunks = [chunk for chunk in response.iter_bytes() if chunk]

    media_type, parameters = _media(content_type)
    assert media_type == "audio/pcm", content_type
    assert parameters.get("rate") == "24000", content_type
    assert parameters.get("bits", "16") == "16", content_type
    assert parameters.get("encoding", "signed-int") == "signed-int", content_type
    assert len(chunks) >= 2, f"one piece of {len(chunks[0])} bytes"
    pcm = b"".join(chunks)
    assert len(pcm) % 2 == 0  # whole 16-bit samples
    seconds = len(pcm) / 2 / 24_000
    assert 0.3 < seconds < 10, f"{seconds:.2f} s of audio for {SPEECH['input']!r}"
    assert max(abs(sample) for sample in _samples(pcm)) > 1000, "silence"


def test_router_lists_kokoro_voices(router: Engine) -> None:
    """`GET /props?model=kokoro` lists Kokoro's voices by name, as the voice adapter reads them."""
    response = httpx2.get(
        f"{router.base_url}/props",
        params={"model": KOKORO},
        headers=router.auth,
        timeout=REQUEST_TIMEOUT_S,
    )

    assert response.status_code == httpx2.codes.OK, response.text
    voices = response.json()["voices"]
    assert "af_heart" in voices  # the default voice, American English
    assert "bm_george" in voices  # a British one


def test_router_serves_a_chat_model_beside_kokoro(router: Engine) -> None:
    """One router serves the voice and the chat model, both loaded at once: speaking does not
    unload the chat model, nor the other way round."""
    with httpx2.Client(
        base_url=router.base_url, headers=router.auth, timeout=REQUEST_TIMEOUT_S
    ) as client:
        speech = client.post(
            "/v1/audio/speech",
            json={"model": KOKORO, "voice": "af_heart", "input": "Hi.", "response_format": "pcm"},
        )
        reply = client.post(
            "/v1/chat/completions",
            json={
                "model": CHAT,
                "messages": [{"role": "user", "content": "Say hello."}],
                "max_tokens": 16,
                "temperature": 0,
            },
        )
        models = client.get("/models")

    assert speech.status_code == httpx2.codes.OK, speech.text
    assert reply.status_code == httpx2.codes.OK, reply.text
    assert reply.json()["choices"][0]["message"]["content"].strip()
    assert models.status_code == httpx2.codes.OK, models.text
    status = {model["id"]: model["status"]["value"] for model in models.json()["data"]}
    assert status == {KOKORO: "loaded", CHAT: "loaded"}


@pytest.mark.parametrize(
    "headers",
    [
        pytest.param({}, id="no-key"),
        pytest.param({"Authorization": "Bearer not-the-key"}, id="another-key"),
    ],
)
def test_router_requires_its_api_key(router: Engine, headers: dict[str, str]) -> None:
    """Every route that reaches a model needs the key. `/health` does not: the engine supervisor
    polls it."""
    chat = {"model": CHAT, "messages": [{"role": "user", "content": "Say hello."}]}
    with httpx2.Client(base_url=router.base_url, headers=headers, timeout=30.0) as client:
        statuses = {
            "chat": client.post("/v1/chat/completions", json=chat).status_code,
            "speech": client.post("/v1/audio/speech", json=SPEECH).status_code,
            "voices": client.get("/props", params={"model": KOKORO}).status_code,
            "models": client.get("/models").status_code,
        }
        health = client.get("/health")

    assert statuses == dict.fromkeys(statuses, httpx2.codes.UNAUTHORIZED)
    assert health.status_code == httpx2.codes.OK


def _transcribe_kokoro(whisper: Engine, router: Engine) -> str:
    """What whisper-server hears in Kokoro saying "Hello there.", sent as the api sends it."""
    speech = httpx2.post(
        f"{router.base_url}/v1/audio/speech",
        json=WHOLE_SPEECH,
        headers=router.auth,
        timeout=REQUEST_TIMEOUT_S,
    )
    assert speech.status_code == httpx2.codes.OK, speech.text
    _, parameters = _media(speech.headers["content-type"])

    response = httpx2.post(
        f"{whisper.base_url}/v1/audio/transcriptions",
        files={"file": ("speech.wav", _wav(speech.content, int(parameters["rate"])), "audio/wav")},
        data={"response_format": "json", "language": "en"},
        timeout=REQUEST_TIMEOUT_S,
    )
    assert response.status_code == httpx2.codes.OK, response.text
    return str(response.json()["text"])


def test_whisper_server_transcribes_kokoro(whisper: Engine, router: Engine) -> None:
    """Kokoro's PCM at 24 kHz, in a WAV file, is transcribed by whisper-server, which resamples
    it to 16 kHz itself (no `--convert`, no ffmpeg)."""
    assert "hello" in _transcribe_kokoro(whisper, router).lower()


# ---------------------------------------------------------------- audit


def test_router_kokoro_speaks_at_the_requested_speed(router: Engine) -> None:
    """The voice's speed setting (0.95 by default, sent as `speed` by the voice adapter) reaches
    Kokoro: it is accepted, and slower speech lasts longer."""
    lengths: dict[float, int] = {}
    with httpx2.Client(
        base_url=router.base_url, headers=router.auth, timeout=REQUEST_TIMEOUT_S
    ) as client:
        for speed in (0.8, 0.95, 1.25):
            body = WHOLE_SPEECH | {"input": "Hello there, how are you today?", "speed": speed}
            response = client.post("/v1/audio/speech", json=body)
            assert response.status_code == httpx2.codes.OK, (speed, response.text)
            lengths[speed] = len(response.content)

    assert lengths[0.8] > lengths[0.95] > lengths[1.25], lengths
    assert lengths[0.8] > 1.25 * lengths[1.25], lengths  # 1.56 times, at an exact pace


def _children(pid: int) -> list[int]:
    """The processes that `pid` started (Linux: the parent in /proc/<pid>/stat)."""
    children: list[int] = []
    for stat in Path("/proc").glob("[0-9]*/stat"):
        with contextlib.suppress(OSError):  # one that ended meanwhile
            fields = stat.read_text().rsplit(")", 1)[1].split()  # after "pid (command)"
            if int(fields[1]) == pid:
                children.append(int(stat.parent.name))
    return children


def _listening_ports(pid: int) -> set[int]:
    """The TCP ports that `pid` listens on (Linux: its sockets in /proc/net/tcp and tcp6)."""
    sockets: set[str] = set()
    with contextlib.suppress(OSError):
        for descriptor in Path(f"/proc/{pid}/fd").iterdir():
            with contextlib.suppress(OSError):
                target = str(descriptor.readlink())
                if target.startswith("socket:["):
                    sockets.add(target.removeprefix("socket:[").removesuffix("]"))
    ports: set[int] = set()
    for table in (Path("/proc/net/tcp"), Path("/proc/net/tcp6")):
        if table.exists():
            for line in table.read_text().splitlines()[1:]:
                fields = line.split()
                if fields[3] == "0A" and fields[9] in sockets:  # 0A: LISTEN
                    ports.add(int(fields[1].rsplit(":", 1)[1], 16))
    return ports


@pytest.mark.skipif(sys.platform != "linux", reason="finds the router's instances in /proc")
def test_router_children_require_the_key(router: Engine) -> None:
    """The router runs each model in an instance of its own, on a port of its own. Each one
    requires the router's key too: they inherit it from the environment (the Task 1 ruling;
    with `--api-key` they would listen open). None has the key on its command line."""
    assert router.key
    with httpx2.Client(
        base_url=router.base_url, headers=router.auth, timeout=REQUEST_TIMEOUT_S
    ) as client:
        chat = client.post("/v1/chat/completions", json=CHAT_REQUEST)
        speech = client.post("/v1/audio/speech", json=WHOLE_SPEECH)
    assert chat.status_code == httpx2.codes.OK, chat.text
    assert speech.status_code == httpx2.codes.OK, speech.text

    children = _children(router.pid)
    for child in children:
        command_line = Path(f"/proc/{child}/cmdline").read_bytes().decode(errors="replace")
        assert router.key not in command_line, child
    instances = {child: ports for child in children if (ports := _listening_ports(child))}
    assert len(instances) >= 2, f"Kokoro's and the chat model's instances: {instances}"
    statuses: dict[str, tuple[int, int]] = {}
    with httpx2.Client(timeout=30.0) as client:
        for ports in instances.values():
            for url in (
                f"http://127.0.0.1:{port}{path}" for port in ports for path in INSTANCE_ROUTES
            ):
                statuses[url] = (
                    client.get(url).status_code,
                    client.get(url, headers=router.auth).status_code,
                )

    # Without the key, refused; with it, answered: the port is an instance, and the key is its.
    assert statuses == dict.fromkeys(statuses, (httpx2.codes.UNAUTHORIZED, httpx2.codes.OK))


def test_whisper_server_loads_a_model_by_its_path(
    whisper: Engine, router: Engine, whisper_file: Path, user_folder: Path
) -> None:
    """The recognition adapter asks whisper-server to load the learner's model by its path
    (`POST /v1/load`) at the start of every conversation. A path with spaces and accents works."""
    folder = user_folder / "modèles à jour"
    folder.mkdir()
    model = folder / "ggml tiny.en q8_0.bin"
    try:
        model.symlink_to(whisper_file.resolve())
    except OSError:  # Windows without the symlink privilege
        shutil.copyfile(whisper_file, model)

    loaded = httpx2.post(
        f"{whisper.base_url}/v1/load",
        files={"model": (None, str(model))},
        timeout=REQUEST_TIMEOUT_S,
    )

    assert loaded.status_code == httpx2.codes.OK, loaded.text
    assert "hello" in _transcribe_kokoro(whisper, router).lower()
