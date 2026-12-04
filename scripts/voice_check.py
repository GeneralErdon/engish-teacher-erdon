"""The listening check for the pinned llama.cpp build: Kokoro says the tutor's eight test sentences.

    uv run scripts/voice_check.py --engines .engines --models <cache> --out <dir> \
        [--reference <dir>]

1. The pinned `llama-server` (`<engines>/llama/`) starts as the app starts it: the router, with a
   preset naming Kokoro `kokoro`, its key in its environment, on 127.0.0.1.
2. Each sentence is asked for as the api asks (`OpenAITextToSpeech` on the local router): the
   default voice at the app's default speed times `LOCAL_VOICE_SPEED_FACTOR`, as PCM16 at 24 kHz,
   and saved as `<out>/NN.wav`. The total length is printed: the speed factor is calibrated so
   that it matches Speaches' 40.3 s for the same sentences at speed 0.95.
3. `<out>/compare.html` plays each sentence, beside the same sentence of an earlier check or of
   Speaches (`--reference`, holding `01.wav` to `08.wav`), if given.

`<models>` is a Hugging Face cache holding `ggml-org/Kokoro-82M-GGUF`: the app's models folder,
or the engine tests' (`~/.cache/voice-tutor-test-models`). It runs in the project: it reads the
api's own constants, so the check and the app cannot drift apart.
"""

import argparse
import html
import json
import os
import secrets
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import wave
from collections.abc import Sequence
from pathlib import Path
from types import FrameType

from vt_api.config import Settings
from vt_api.domain.engines import RouterModel, executable, llama_argv, llama_env, router_preset
from vt_api.domain.speech import (
    KOKORO_ALIAS,
    KOKORO_MMPROJ_FILE,
    KOKORO_MODEL_FILE,
    LOCAL_VOICE,
    LOCAL_VOICE_SPEED_FACTOR,
)

SENTENCES: Sequence[str] = (
    "Hi! I'm your English tutor. What would you like to talk about today?",
    'Great job. Just one small correction: we say "I have lived here for three years", '
    'not "I live here since three years".',
    "Did you read the article I mentioned? I read it yesterday, and I'd love to hear what you "
    "think.",
    "The meeting moved to 3:30 p.m. on Tuesday, November 4th, so we have about forty-five minutes.",
    'Let\'s practise the "th" sound: think, though, thorough, and throughout.',
    "My friend Siobhan from Edinburgh keeps her notes in Obsidian, and Nguyen prefers Notion.",
    "If you're not sure, try rephrasing it: could you tell me where the station is?",
    "Wow, that's interesting! How did you feel when it happened? Were you nervous, or excited?",
)
"""The listening test's sentences (the spec's "eight tutor sentences"): a greeting, a correction
with quotes, tenses, numbers and times, a sound drill, names, a rephrasing, questions."""

VOICE = "af_heart"
"""The app's default voice (container.py)."""

SAMPLE_RATE = 24_000
"""Kokoro's PCM16, mono."""

START_TIMEOUT_S = 120.0
SPEECH_TIMEOUT_S = 300.0
"""A first request loads Kokoro."""


def compare_html(
    sentences: Sequence[str], generated: Sequence[str], reference: Sequence[str] | None = None
) -> str:
    """A page that plays each sentence's generated audio, beside its reference if given. URLs are
    relative to the page, written as given."""
    rows = []
    for index, sentence in enumerate(sentences):
        players = [f'<audio controls preload="none" src="{html.escape(generated[index])}"></audio>']
        if reference is not None:
            players.append(
                f'<audio controls preload="none" src="{html.escape(reference[index])}"></audio>'
            )
        rows.append(f"<li><p>{html.escape(sentence)}</p>\n<div>{''.join(players)}</div></li>")
    columns = "this build, then the reference" if reference is not None else "this build"
    return (
        "<!doctype html>\n"
        '<html lang="en"><head><meta charset="utf-8"><title>Voice check</title>\n'
        "<style>body{font-family:sans-serif;max-width:52rem;margin:2rem auto;padding:0 1rem}"
        "li{margin-bottom:1.5rem}audio{margin-right:1rem}</style></head>\n"
        f"<body><h1>Voice check</h1><p>Each sentence: {columns}.</p>\n<ol>\n"
        + "\n".join(rows)
        + "\n</ol></body></html>\n"
    )


# ---------------------------------------------------------------- finding the files


def _kokoro_files(models: Path) -> tuple[Path, Path]:
    """Kokoro's model and mmproj in a Hugging Face cache: the snapshot `refs/main` names, else
    the one that holds both files (the engine tests' cache has no refs)."""
    if not models.is_dir():
        raise SystemExit(f"{models}: no such folder (a Hugging Face cache holding Kokoro)")
    repo = models / ("models--" + LOCAL_VOICE.model_id.replace("/", "--"))
    snapshots = repo / "snapshots"
    if not snapshots.is_dir():
        raise SystemExit(f"{models}: no Kokoro ({LOCAL_VOICE.model_id}) in this cache")
    ref = repo / "refs" / "main"
    candidates = [snapshots / ref.read_text(encoding="utf-8").strip()] if ref.is_file() else []
    candidates += sorted(
        (path for path in snapshots.iterdir() if path.is_dir()),
        key=lambda path: path.stat().st_mtime,
        reverse=True,
    )
    for snapshot in candidates:
        model, mmproj = snapshot / KOKORO_MODEL_FILE, snapshot / KOKORO_MMPROJ_FILE
        if model.is_file() and mmproj.is_file():
            return model, mmproj
    for snapshot in candidates:
        for name in (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE):
            if (snapshot / name).is_file():
                missing = KOKORO_MMPROJ_FILE if name == KOKORO_MODEL_FILE else KOKORO_MODEL_FILE
                raise SystemExit(f"{snapshot}: Kokoro has no {missing}")
    raise SystemExit(f"{models}: no Kokoro files ({KOKORO_MODEL_FILE}, {KOKORO_MMPROJ_FILE})")


def _references(folder: Path) -> list[Path]:
    if not folder.is_dir():
        raise SystemExit(f"{folder}: no such reference folder")
    files = [folder / f"{index:02d}.wav" for index in range(1, len(SENTENCES) + 1)]
    for file in files:
        if not file.is_file():
            raise SystemExit(f"{folder}: no {file.name} among the reference WAVs")
    return files


# ---------------------------------------------------------------- llama-server


def _free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port: int = probe.getsockname()[1]
        return port


def _last_lines(log: Path, count: int = 20) -> str:
    try:
        text = log.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""
    return "\n".join(text.splitlines()[-count:])


def _wait_healthy(server: subprocess.Popen[bytes], base: str, log: Path) -> None:
    deadline = time.monotonic() + START_TIMEOUT_S
    while time.monotonic() < deadline:
        status = server.poll()
        if status is not None:
            # A missing Vulkan library or DLL says so only in llama-server's own output.
            raise SystemExit(
                f"llama-server exited with status {status} before it was ready. "
                f"The end of its log ({log}):\n{_last_lines(log)}"
            )
        try:
            with urllib.request.urlopen(f"{base}/health", timeout=5) as answer:  # noqa: S310
                if answer.status == 200:
                    return
        except urllib.error.HTTPError as error:
            error.close()  # 503 while it starts
        except OSError:
            pass  # not listening yet
        time.sleep(0.2)
    raise SystemExit(f"llama-server did not answer {base}/health within {START_TIMEOUT_S:.0f} s")


def _speak(base: str, key: str, sentence: str, speed: float) -> bytes:
    """What `OpenAITextToSpeech` sends to the local router (adapters/openai_tts.py)."""
    body = {
        "model": KOKORO_ALIAS,
        "voice": VOICE,
        "input": sentence,
        "response_format": "pcm",
        "stream_format": "audio",
        "speed": speed,
    }
    request = urllib.request.Request(  # noqa: S310 (our own server on 127.0.0.1)
        f"{base}/v1/audio/speech",
        data=json.dumps(body).encode(),
        headers={"Content-Type": "application/json", "Authorization": f"Bearer {key}"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(request, timeout=SPEECH_TIMEOUT_S) as answer:  # noqa: S310
            pcm: bytes = answer.read()
            return pcm
    except urllib.error.HTTPError as error:
        with error:
            detail = error.read().decode("utf-8", "replace")[:300]
        raise SystemExit(
            f"llama-server answered {error.code} to a speech request: {detail}"
        ) from None


def _stop(server: subprocess.Popen[bytes]) -> None:
    if server.poll() is None:
        server.terminate()
        try:
            server.wait(timeout=15)
        except subprocess.TimeoutExpired:
            server.kill()
            server.wait()


def _terminated(signum: int, frame: FrameType | None) -> None:
    """A SIGTERM (`kill`, `timeout`) ends the check through its `finally`: llama-server stops."""
    raise SystemExit(128 + signum)


def _write_wav(path: Path, pcm: bytes) -> float:
    with wave.open(str(path), "wb") as out:
        out.setnchannels(1)
        out.setsampwidth(2)
        out.setframerate(SAMPLE_RATE)
        out.writeframes(pcm)
    return len(pcm) / 2 / SAMPLE_RATE


# ---------------------------------------------------------------- the command


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="voice_check.py", description=__doc__.splitlines()[0])
    parser.add_argument("--engines", type=Path, required=True, help="e.g. .engines")
    parser.add_argument("--models", type=Path, required=True, help="a Hugging Face cache")
    parser.add_argument("--out", type=Path, required=True, help="where the WAVs and page go")
    parser.add_argument("--reference", type=Path, help="01.wav to 08.wav to compare with")
    args = parser.parse_args(argv)

    # Everything is checked before llama-server starts.
    if not args.engines.is_dir():
        raise SystemExit(f"{args.engines}: no such engines folder (just engines)")
    binary = executable(args.engines, "llama", windows=sys.platform == "win32")
    if not binary.is_file():
        raise SystemExit(f"{binary}: no llama-server in the engines folder (just engines)")
    model, mmproj = _kokoro_files(args.models)
    # Read now: the reference may be `--out` itself (an earlier check) or the copies its page
    # plays, which this run overwrites.
    references = (
        [(file.name, file.read_bytes()) for file in _references(args.reference)]
        if args.reference is not None
        else None
    )

    speed = Settings.model_fields["tts_speed"].default * LOCAL_VOICE_SPEED_FACTOR
    key = secrets.token_urlsafe(32)
    port = _free_port()
    base = f"http://127.0.0.1:{port}"
    pcms: list[bytes] = []
    args.out.mkdir(parents=True, exist_ok=True)
    log = args.out / "llama-server.log"
    previous = signal.signal(signal.SIGTERM, _terminated)
    with (
        tempfile.TemporaryDirectory(prefix="vt-voice-check-") as scratch,
        log.open("wb") as output,
    ):
        preset = Path(scratch) / "models.ini"
        preset.write_text(
            router_preset([RouterModel(KOKORO_ALIAS, model, mmproj)]), encoding="utf-8"
        )
        # As the app's launcher: none of the caller's llama.cpp settings, the key in the env.
        env = {name: value for name, value in os.environ.items() if not name.startswith("LLAMA_")}
        env |= llama_env(key)
        server = subprocess.Popen(  # noqa: S603 (the pinned binary, our own arguments)
            llama_argv(binary, port=port, preset=preset),
            env=env,
            stdout=output,
            stderr=subprocess.STDOUT,
        )
        try:
            _wait_healthy(server, base, log)
            for sentence in SENTENCES:
                pcms.append(_speak(base, key, sentence, speed))
        finally:
            _stop(server)
            signal.signal(signal.SIGTERM, previous)

    total = 0.0
    generated = []
    for index, pcm in enumerate(pcms, start=1):
        name = f"{index:02d}.wav"
        total += _write_wav(args.out / name, pcm)
        generated.append(name)
    linked = None
    if references is not None:
        (args.out / "reference").mkdir(exist_ok=True)
        linked = []
        for name, content in references:
            (args.out / "reference" / name).write_bytes(content)
            linked.append(f"reference/{name}")
    page = compare_html(SENTENCES, generated, linked)
    (args.out / "compare.html").write_text(page, encoding="utf-8")
    print(
        f"{len(pcms)} sentences at speed {speed:.3f} (factor {LOCAL_VOICE_SPEED_FACTOR}): "
        f"total {total:.2f} s; {args.out / 'compare.html'}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
