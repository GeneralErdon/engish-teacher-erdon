"""`scripts/device_models.py`: fetches the speech models the phone app carries (Kokoro, its voices,
the recognizer) from Hugging Face at fixed revisions, each checked against its SHA-256.

All offline: `urllib.request.urlopen` is replaced by a stand-in that serves bytes by URL and records
every URL asked for. The tests of `fetch` give it small `File`s of their own; the tables themselves
are checked against what the Rust crate loads (`voice::VOICES`, `hearing::RECOGNIZER_ID`, Kokoro's
build) and what the measurement says (`examples/measure/`).

Plan: android-m2-live-calls, Task 2 Step 2.
"""

import hashlib
import io
import re
import struct
import sys
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path

import device_models
import pytest

REPO = Path(__file__).resolve().parents[2]
CRATE = REPO / "packages/device-speech"


def _sha256(content: bytes) -> str:
    return hashlib.sha256(content).hexdigest()


def _url(file: device_models.File) -> str:
    repository, revision = device_models.REPOSITORIES[file.repository]
    return f"https://huggingface.co/{repository}/resolve/{revision}/{file.path}"


def _voice(content: bytes) -> device_models.File:
    """A voice of Kokoro's whose table entry expects `content`."""
    return device_models.File(
        "kokoro/voices/af_test.bin", "kokoro", "voices/af_test.bin", _sha256(content)
    )


def _files(folder: Path) -> list[Path]:
    return sorted(path for path in folder.rglob("*") if path.is_file())


@dataclass
class Hub:
    """Hugging Face's stand-in: what it serves, by URL, and every URL asked for, in order."""

    files: dict[str, bytes] = field(default_factory=dict)
    asked: list[str] = field(default_factory=list)

    def publish(self, file: device_models.File, content: bytes) -> None:
        self.files[_url(file)] = content


@pytest.fixture
def hub(monkeypatch: pytest.MonkeyPatch) -> Hub:
    hub = Hub()

    def urlopen(url: str, timeout: float) -> io.BytesIO:
        hub.asked.append(url)
        if url not in hub.files:
            raise urllib.error.URLError(f"{url} is not on the hub")
        return io.BytesIO(hub.files[url])

    monkeypatch.setattr(urllib.request, "urlopen", urlopen)
    return hub


# ---------------------------------------------------------------- fetching one file


def test_a_file_comes_from_its_repository_at_its_revision(hub: Hub, tmp_path: Path) -> None:
    content = b"a voice, 256 numbers per row"
    file = _voice(content)
    hub.publish(file, content)

    device_models.fetch(file, tmp_path)

    assert (tmp_path / file.name).read_bytes() == content
    repository, revision = device_models.REPOSITORIES["kokoro"]
    assert hub.asked == [
        f"https://huggingface.co/{repository}/resolve/{revision}/voices/af_test.bin"
    ]
    assert _files(tmp_path) == [tmp_path / file.name], "a partial download was left behind"


def test_a_wrong_sha256_leaves_no_file(hub: Hub, tmp_path: Path) -> None:
    file = _voice(b"what the table expects")
    hub.publish(file, b"what the hub sent instead")

    with pytest.raises(SystemExit, match=file.sha256):
        device_models.fetch(file, tmp_path)

    assert _files(tmp_path) == []


def test_a_wrong_download_keeps_the_right_file_that_was_there(hub: Hub, tmp_path: Path) -> None:
    # A file right for an older table, and a hub that now sends something else.
    old = b"the voice as it was"
    file = _voice(b"the voice as the table has it now")
    hub.publish(file, b"neither of them")
    target = tmp_path / file.name
    target.parent.mkdir(parents=True)
    target.write_bytes(old)

    with pytest.raises(SystemExit):
        device_models.fetch(file, tmp_path)

    assert target.read_bytes() == old
    assert _files(tmp_path) == [target]


def test_a_right_file_is_not_fetched_again(hub: Hub, tmp_path: Path) -> None:
    content = b"a voice"
    file = _voice(content)
    target = tmp_path / file.name
    target.parent.mkdir(parents=True)
    target.write_bytes(content)

    device_models.fetch(file, tmp_path)

    assert hub.asked == []
    assert target.read_bytes() == content


def test_a_damaged_file_is_fetched_again(hub: Hub, tmp_path: Path) -> None:
    content = b"a whole voice"
    file = _voice(content)
    hub.publish(file, content)
    target = tmp_path / file.name
    target.parent.mkdir(parents=True)
    target.write_bytes(content[:7])

    device_models.fetch(file, tmp_path)

    assert target.read_bytes() == content
    assert hub.asked == [_url(file)]


# ---------------------------------------------------------------- making Kokoro run on RTen

KOKORO_BUILDS = [
    ("kokoro/quantized.onnx", "onnx/model_quantized.onnx"),
    ("kokoro/q8f16.onnx", "onnx/model_q8f16.onnx"),
    ("kokoro/f32.onnx", "onnx/model.onnx"),
]

# Each number format, and the size of one sample in it.
NUMBERS = [("<f", 4), ("<e", 2)]


def _window(number: str) -> bytes:
    """The start of Kokoro's STFT window as the script looks for it, in `number`'s format."""
    return dict(device_models.WINDOWS)[number]


# The phase of Kokoro's harmonic source: `atan2(imag, real)`, which the export spells out where
# `real < 0` as `Where(Greater(imag, 0), atan + pi, atan - pi)`. A bin whose imaginary part is
# exactly 0 gets -pi where torch's `atan2` gives +pi: a steady tone at 4800 and 9600 Hz on `RTen`.
GENERATOR = "/decoder/decoder/generator/"
IMAG = f"{GENERATOR}Gather_5_output_0"
ZERO = f"{GENERATOR}Constant_20_output_0"
ABOVE = f"{GENERATOR}Greater_output_0"
PLUS_PI = f"{GENERATOR}Add_1_output_0"
MINUS_PI = f"{GENERATOR}Sub_output_0"


def _inputs(*names: str) -> bytes:
    """A node's inputs as ONNX writes them: field 1 (0x0a), the length, the name."""
    return b"".join(bytes([0x0A, len(name)]) + name.encode() for name in names)


def _node(inputs: bytes, output: str, op: str) -> bytes:
    """The rest of a node after its inputs: output (field 2), name (3) and operator (4)."""
    fields = ((0x12, f"{GENERATOR}{output}_output_0"), (0x1A, f"{GENERATOR}{output}"), (0x22, op))
    return inputs + b"".join(bytes([tag, len(text)]) + text.encode() for tag, text in fields)


# As the export has them: imag > 0, then imag > 0 ? atan + pi : atan - pi.
GREATER = _inputs(IMAG, ZERO)
WHERE = _inputs(ABOVE, PLUS_PI, MINUS_PI)
# As torch's `atan2` means them: 0 > imag, then imag < 0 ? atan - pi : atan + pi.
LESS = _inputs(ZERO, IMAG)
WHERE_FIXED = _inputs(ABOVE, MINUS_PI, PLUS_PI)


def _kokoro_like() -> bytes:
    """Bytes shaped like a Kokoro build where it matters: the fused node twice, the window in both
    number formats, and the phase's two nodes, among other bytes."""
    fused, full, half = device_models.FUSED, _window("<f"), _window("<e")
    phase = _node(GREATER, "Greater", "Greater") + b"\n\xd5\x01" + _node(WHERE, "Where", "Where")
    return b"graph" + fused + b"weights" + full + b"more" + half + b"more" + phase + fused + b"end"


def test_the_einsum_node_takes_exactly_the_fused_nodes_place() -> None:
    # The node sits inside length-prefixed messages: any other length would break the file.
    assert len(device_models.STANDARD) == len(device_models.FUSED)
    # The comment that pads it has a one-byte length.
    assert 0 <= device_models.PADDING < 0x80
    assert b"com.microsoft" not in device_models.STANDARD


def test_the_window_is_the_same_in_both_number_formats() -> None:
    full = struct.unpack("<6f", _window("<f"))
    half = struct.unpack("<6e", _window("<e"))

    assert full[0] == 0.0
    assert half[0] == 0.0
    assert all(abs(a - b) < 1e-3 for a, b in zip(full, half, strict=True)), (full, half)
    # A window's rise from its zero.
    assert list(full) == sorted(full)


@pytest.mark.parametrize(("number", "size"), NUMBERS)
def test_only_the_windows_first_sample_changes(tmp_path: Path, number: str, size: int) -> None:
    window = _window(number)
    raw = b"weights before" + window + b"weights after"
    kokoro = tmp_path / "kokoro.onnx"
    kokoro.write_bytes(raw)

    device_models.adapt(kokoro)

    adapted = kokoro.read_bytes()
    assert len(adapted) == len(raw)
    at = raw.index(window)
    changed = [i for i, (a, b) in enumerate(zip(raw, adapted, strict=True)) if a != b]
    assert changed, "the window was left as it was"
    assert all(at <= i < at + size for i in changed), changed
    count = len(window) // size
    (first, *rest) = struct.unpack(f"{number[0]}{count}{number[1]}", adapted[at : at + len(window)])
    # 100 dB under the voice: no sound, but no 0 / 0.
    assert abs(first - 1e-5) < 1e-7, first
    assert rest == list(struct.unpack(f"{number[0]}{count}{number[1]}", window)[1:])


def test_a_build_without_the_window_or_the_node_is_kept(tmp_path: Path) -> None:
    raw = b"another model: " + _window("<f")[4:] + _window("<e")[2:]
    kokoro = tmp_path / "kokoro.onnx"
    kokoro.write_bytes(raw)

    device_models.adapt(kokoro)

    assert kokoro.read_bytes() == raw


def test_an_empty_bins_phase_is_plus_pi_as_in_torch(tmp_path: Path) -> None:
    greater = _node(GREATER, "Greater", "Greater")
    where = _node(WHERE, "Where", "Where")
    raw = b"graph" + greater + b"\n\xd5\x01" + where + b"end"
    kokoro = tmp_path / "kokoro.onnx"
    kokoro.write_bytes(raw)

    device_models.adapt(kokoro)

    adapted = kokoro.read_bytes()
    assert len(adapted) == len(raw)
    # The inputs change places where they are; the rest of each node stays as it was.
    expected = raw.replace(GREATER, LESS).replace(WHERE, WHERE_FIXED)
    assert adapted == expected
    assert adapted.index(LESS) == raw.index(GREATER)
    assert adapted.index(WHERE_FIXED) == raw.index(WHERE)


def test_the_phases_inputs_change_places_and_keep_their_length() -> None:
    assert len(LESS) == len(GREATER)
    assert len(WHERE_FIXED) == len(WHERE)
    # Every name fits a one-byte length, as in the fixture's fields.
    assert all(len(name) < 0x80 for name in (IMAG, ZERO, ABOVE, PLUS_PI, MINUS_PI))


def test_the_phase_is_fixed_along_with_the_node_and_the_window(tmp_path: Path) -> None:
    raw = _kokoro_like()
    kokoro = tmp_path / "kokoro.onnx"
    kokoro.write_bytes(raw)

    device_models.adapt(kokoro)

    adapted = kokoro.read_bytes()
    assert len(adapted) == len(raw)
    assert b"FusedMatMul" not in adapted
    assert adapted.count(device_models.STANDARD) == 2
    assert _window("<f") not in adapted
    assert _window("<e") not in adapted
    assert GREATER not in adapted
    assert WHERE not in adapted
    assert adapted.count(LESS) == 1
    assert adapted.count(WHERE_FIXED) == 1


@pytest.mark.parametrize(
    "raw",
    [
        # Already as torch means it: adapting is not a toggle.
        pytest.param(b"graph" + LESS + b"between" + WHERE_FIXED + b"end", id="already-fixed"),
        # The same names, but not as a node's inputs.
        pytest.param(
            b"names " + IMAG.encode() + ZERO.encode() + ABOVE.encode() + PLUS_PI.encode(),
            id="bare-names",
        ),
        # The inputs apart, in other nodes, or of other nodes.
        pytest.param(
            _inputs(IMAG)
            + b"x"
            + _inputs(ZERO)
            + _inputs(ABOVE, PLUS_PI)
            + b"y"
            + _inputs(MINUS_PI),
            id="apart",
        ),
        pytest.param(
            _inputs(f"{GENERATOR}Gather_50_output_0", ZERO)
            + _inputs(f"{GENERATOR}Greater_1_output_0", PLUS_PI, MINUS_PI),
            id="other-nodes",
        ),
    ],
)
def test_bytes_without_the_phases_nodes_are_left_alone(tmp_path: Path, raw: bytes) -> None:
    kokoro = tmp_path / "kokoro.onnx"
    kokoro.write_bytes(raw)

    device_models.adapt(kokoro)

    assert kokoro.read_bytes() == raw


@pytest.mark.parametrize(("name", "path"), KOKORO_BUILDS)
def test_every_kokoro_build_is_made_to_run_on_rten(
    hub: Hub, tmp_path: Path, name: str, path: str
) -> None:
    raw = _kokoro_like()
    adapted_by_hand = tmp_path / "by-hand.onnx"
    adapted_by_hand.write_bytes(raw)
    device_models.adapt(adapted_by_hand)
    expected = adapted_by_hand.read_bytes()
    file = device_models.File(name, "kokoro", path, _sha256(expected))
    hub.publish(file, raw)
    dest = tmp_path / "models"

    device_models.fetch(file, dest)

    content = (dest / file.name).read_bytes()
    assert content == expected
    assert len(content) == len(raw)
    assert b"FusedMatMul" not in content
    assert _window("<f") not in content
    assert _window("<e") not in content
    assert GREATER not in content
    assert WHERE not in content
    assert LESS in content
    assert WHERE_FIXED in content


@pytest.mark.parametrize(
    ("name", "repository", "path"),
    [
        ("kokoro/voices/af_heart.bin", "kokoro", "voices/af_heart.bin"),
        ("moonshine-tiny/encoder.onnx", "moonshine-tiny", "onnx/encoder_model_quantized.onnx"),
        ("moonshine-tiny/tokenizer.json", "moonshine-tiny", "tokenizer.json"),
        ("whisper-tiny.en/decoder.onnx", "whisper-tiny.en", "onnx/decoder_model_merged.onnx"),
    ],
)
def test_files_other_than_kokoros_builds_are_kept_as_they_come(
    hub: Hub, tmp_path: Path, name: str, repository: str, path: str
) -> None:
    raw = _kokoro_like()
    file = device_models.File(name, repository, path, _sha256(raw))
    hub.publish(file, raw)

    device_models.fetch(file, tmp_path)

    assert (tmp_path / file.name).read_bytes() == raw


# ---------------------------------------------------------------- what is fetched


def _fetched(monkeypatch: pytest.MonkeyPatch, dest: Path, *options: str) -> list[str]:
    names: list[str] = []

    def fetch(file: device_models.File, folder: Path) -> None:
        assert folder == dest
        names.append(file.name)

    monkeypatch.setattr(device_models, "fetch", fetch)
    monkeypatch.setattr(sys, "argv", ["device_models.py", str(dest), *options])
    device_models.main()
    return names


def test_by_default_what_ships(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    names = _fetched(monkeypatch, tmp_path)

    assert sorted(names) == sorted(file.name for file in device_models.SHIPPED)


def test_all_adds_what_only_the_measurement_needs(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    names = _fetched(monkeypatch, tmp_path, "--all")

    everything = device_models.SHIPPED + device_models.MEASURED
    assert sorted(names) == sorted(file.name for file in everything)


def test_one_wrong_file_fails_the_run_and_leaves_nothing_half_done(
    hub: Hub, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    name, path = "kokoro/voices/af_good.bin", "voices/af_good.bin"
    good = device_models.File(name, "kokoro", path, _sha256(b"good"))
    bad = _voice(b"what the table expects")
    hub.publish(good, b"good")
    hub.publish(bad, b"what the hub sent instead")
    monkeypatch.setattr(device_models, "SHIPPED", (bad, good))
    monkeypatch.setattr(sys, "argv", ["device_models.py", str(tmp_path)])

    with pytest.raises(SystemExit, match=bad.sha256):
        device_models.main()

    # The good one may have been cancelled before it started: then the next run fetches it.
    left = _files(tmp_path)
    assert set(left) <= {tmp_path / good.name}, left
    for landed in left:
        assert landed.read_bytes() == b"good"


def test_every_file_is_listed_once_with_a_known_repository_and_a_sha256() -> None:
    everything = device_models.SHIPPED + device_models.MEASURED
    names = [file.name for file in everything]
    assert len(names) == len(set(names)), "a file is listed twice"
    for file in everything:
        assert file.repository in device_models.REPOSITORIES, file
        assert re.fullmatch(r"[0-9a-f]{64}", file.sha256), file
        assert not file.name.startswith("/"), file
        assert ".." not in file.name, file
    for repository, revision in device_models.REPOSITORIES.values():
        assert re.fullmatch(r"[0-9a-f]{40}", revision), repository


# ---------------------------------------------------------------- the tables against the crate


def _rust(path: str) -> str:
    return (CRATE / path).read_text(encoding="utf-8")


def _voices(files: tuple[device_models.File, ...]) -> set[str]:
    return {
        match[1]
        for file in files
        if (match := re.fullmatch(r"kokoro/voices/(\w+)\.bin", file.name)) is not None
    }


def test_the_shipped_voices_are_the_ones_the_app_offers() -> None:
    source = _rust("src/voice.rs")
    offered = source.partition("pub static VOICES")[2].partition("]")[0]
    voices = set(re.findall(r'"([a-z]{2}_[a-z]+)"', offered))
    assert voices, "no voice found in voice::VOICES"

    assert _voices(device_models.SHIPPED) == voices


def test_the_measurement_voices_are_fetched_with_all() -> None:
    source = "\n".join(
        path.read_text(encoding="utf-8") for path in sorted((CRATE / "examples").rglob("*.rs"))
    )

    def listed(name: str) -> list[str]:
        found = re.search(rf"const {name}: \[&str; \d+\] = \[([^\]]*)\]", source)
        return re.findall(r'"(\w+)"', found[1]) if found else []

    english, spanish = listed("ENGLISH"), listed("SPANISH")
    assert english, "no English voice found in examples/"
    assert spanish, "no Spanish voice found in examples/"

    assert set(english) <= _voices(device_models.SHIPPED)
    assert set(spanish) <= _voices(device_models.MEASURED)
    assert not set(spanish) & _voices(device_models.SHIPPED), "a Spanish voice in the app"


def test_the_shipped_recognizer_is_the_one_the_app_loads() -> None:
    hearing = _rust("src/hearing.rs")
    chosen = re.search(r'RECOGNIZER_ID: &str = "device/([^"]+)"', hearing)
    assert chosen is not None, "no RECOGNIZER_ID in hearing.rs"
    loaded = re.search(r'load\(&\*source, "([^"]+)"\)', hearing)
    assert loaded is not None, "DeviceHearing::new loads no named folder"
    assert loaded[1] == chosen[1], "RECOGNIZER_ID names another model than the one loaded"

    folders = {file.name.partition("/")[0] for file in device_models.SHIPPED}
    assert folders == {"kokoro", chosen[1]}
    shipped = {file.name for file in device_models.SHIPPED}
    for part in ("encoder.onnx", "decoder.onnx", "tokenizer.json"):
        assert f"{chosen[1]}/{part}" in shipped


def test_the_shipped_kokoro_is_the_build_the_app_loads() -> None:
    build = re.search(r'const SHIPPED: &str = "([^"]+)"', _rust("src/kokoro.rs"))
    assert build is not None, "no SHIPPED build in kokoro.rs"

    builds = [file.name for file in device_models.SHIPPED if file.name.endswith(".onnx")]
    assert build[1] in builds
    assert [name for name in builds if name.startswith("kokoro/")] == [build[1]]
