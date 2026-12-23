"""Fetch the speech models the phone app carries: Kokoro, its voices and the recognizer.

    uv run --no-project scripts/device_models.py packages/device-speech/models [--all]

By default, what ships. `--all` adds what only the measurement needs: the other recognizers, the
full-size builds and three Spanish voices (`packages/device-speech/examples/measure/`).

Every file comes from Hugging Face at a fixed revision and is checked against its SHA-256; one
already right is not downloaded again. Standard library only.
"""

import argparse
import hashlib
import struct
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import NamedTuple

BLOCK = 1 << 20

# Repository and revision, by the name the table uses.
REPOSITORIES = {
    "kokoro": (
        "onnx-community/Kokoro-82M-v1.0-ONNX",
        "1939ad2a8e416c0acfeecc08a694d14ef25f2231",
    ),
    "moonshine-tiny": (
        "onnx-community/moonshine-tiny-ONNX",
        "a6da1241cd305dcd64eab1edbd615f2bb9aabb95",
    ),
    "moonshine-base": (
        "onnx-community/moonshine-base-ONNX",
        "b1e9b6aae3c3c7298f10c3798393fdf38e8fbbad",
    ),
    "whisper-tiny.en": (
        "onnx-community/whisper-tiny.en",
        "794207fec2761281fe63a23a94b7e9f53a4efbc1",
    ),
    "whisper-base.en": (
        "onnx-community/whisper-base.en",
        "51eefc0af78b103839eda9e7e4f4186acc6517fe",
    ),
}


class File(NamedTuple):
    """Where a file goes, the repository and path it comes from, and its SHA-256."""

    name: str
    repository: str
    path: str
    sha256: str


SHIPPED = (
    File(
        "kokoro/voices/af_alloy.bin",
        "kokoro",
        "voices/af_alloy.bin",
        "c4a6b876047fd7fb472edf4ebd63cfac7c3b958a7cae7c106e8f038ca6308c45",
    ),
    File(
        "kokoro/voices/af_aoede.bin",
        "kokoro",
        "voices/af_aoede.bin",
        "4a004c33430762e2461eedb2013fad808ef4ab3121f5300f554476caf58d8361",
    ),
    File(
        "kokoro/voices/af_bella.bin",
        "kokoro",
        "voices/af_bella.bin",
        "f69d836209b78eb8c66e75e3cda491e26ea838a3674257e9d4e5703cbaf55c8b",
    ),
    File(
        "kokoro/voices/af_heart.bin",
        "kokoro",
        "voices/af_heart.bin",
        "d583ccff3cdca2f7fae535cb998ac07e9fcb90f09737b9a41fa2734ec44a8f0b",
    ),
    File(
        "kokoro/voices/af_jessica.bin",
        "kokoro",
        "voices/af_jessica.bin",
        "a240a5e3c15b43563d6e923bdca8ef5613a23471d9b77653694012435df23bd8",
    ),
    File(
        "kokoro/voices/af_kore.bin",
        "kokoro",
        "voices/af_kore.bin",
        "9be5221b6a941c04b561959b8ff0b06e809444dcc4ab7e75a7b23606f691819e",
    ),
    File(
        "kokoro/voices/af_nicole.bin",
        "kokoro",
        "voices/af_nicole.bin",
        "cd2191ab31b914ed7b318416b0e4440fdf392ddad9106a060819aa600a64f59a",
    ),
    File(
        "kokoro/voices/af_nova.bin",
        "kokoro",
        "voices/af_nova.bin",
        "18778272caa0d0eebaea251c35fd635f038434f9eee5e691d02a174bd328414f",
    ),
    File(
        "kokoro/voices/af_river.bin",
        "kokoro",
        "voices/af_river.bin",
        "00a2bcf82b1d86e8f19902ede58c65ccf6c0e43b44b7d74fad54e5d8933c9c30",
    ),
    File(
        "kokoro/voices/af_sarah.bin",
        "kokoro",
        "voices/af_sarah.bin",
        "4409fbc125afabacc615d94db5398d847006a737b0247d6892b7a9a0007a2f0a",
    ),
    File(
        "kokoro/voices/af_sky.bin",
        "kokoro",
        "voices/af_sky.bin",
        "4435255c9744f3f31659e0d714ab7689bf65d9e77ec1cce060f083912614f0b9",
    ),
    File(
        "kokoro/voices/am_adam.bin",
        "kokoro",
        "voices/am_adam.bin",
        "162b035ed91cfc48b6046982184c645f72edcdd1b82843347f605d7bf7b15716",
    ),
    File(
        "kokoro/voices/am_echo.bin",
        "kokoro",
        "voices/am_echo.bin",
        "3968b92c3c4cd1c4416dbded36c13eaa388a90d5788d02a13e4d781f5f8cf3c3",
    ),
    File(
        "kokoro/voices/am_eric.bin",
        "kokoro",
        "voices/am_eric.bin",
        "e8b5be17edd1e3636901ce7598baafe2dc8dd8ff707a0c23bf9e461add7e2832",
    ),
    File(
        "kokoro/voices/am_fenrir.bin",
        "kokoro",
        "voices/am_fenrir.bin",
        "c27989f741f7ee34d273a39d8a595cc0837d35f5ced9a29b7cc162614616df43",
    ),
    File(
        "kokoro/voices/am_liam.bin",
        "kokoro",
        "voices/am_liam.bin",
        "52403be32fd047c6a44517cb0bcd6b134f2a18baa73e70ef41651e0eab921ade",
    ),
    File(
        "kokoro/voices/am_michael.bin",
        "kokoro",
        "voices/am_michael.bin",
        "1d1f21dd8da39c30705cd4c75d039d265e9bc4a2a93ed09bc9e1b1225eb95ba1",
    ),
    File(
        "kokoro/voices/am_onyx.bin",
        "kokoro",
        "voices/am_onyx.bin",
        "da5d135b424164916d75a68ffb4c2abce3d7d5ccc82dd1ee6cf447ce286145e6",
    ),
    File(
        "kokoro/voices/am_puck.bin",
        "kokoro",
        "voices/am_puck.bin",
        "fcf73c989033e9233e0b98713eca600c8c74dcc1614b37009d5450ff4a2274a0",
    ),
    File(
        "kokoro/voices/am_santa.bin",
        "kokoro",
        "voices/am_santa.bin",
        "61150cf726ab6c5ed7a99f90a304f91f5a72c00c592e89ec94e5df11c319227a",
    ),
    File(
        "kokoro/voices/bf_alice.bin",
        "kokoro",
        "voices/bf_alice.bin",
        "08afa6ba24da61ea5e8efa139e5aadc938d83f0a6da5a900adaf763ac1da5573",
    ),
    File(
        "kokoro/voices/bf_emma.bin",
        "kokoro",
        "voices/bf_emma.bin",
        "669fe0647f9dd04fcab92f1439a40eeb4c8b4ab1f82e4996fe3d918ce4a63b73",
    ),
    File(
        "kokoro/voices/bf_isabella.bin",
        "kokoro",
        "voices/bf_isabella.bin",
        "3754352c4aaa46d17f27654ab7518d65b62ad6163a0f55a5f4330c2da2c4e94f",
    ),
    File(
        "kokoro/voices/bf_lily.bin",
        "kokoro",
        "voices/bf_lily.bin",
        "5e0ee32ebe64a467124976b14e69590746f1c4ce41a12b587a50c862edfea335",
    ),
    File(
        "kokoro/voices/bm_daniel.bin",
        "kokoro",
        "voices/bm_daniel.bin",
        "6b3194bbceffb746733cbc22c8f593dd44e401a71d53895a2dca891bc595a1e8",
    ),
    File(
        "kokoro/voices/bm_fable.bin",
        "kokoro",
        "voices/bm_fable.bin",
        "f889083196807b4adb15e9204252165f503b8d33d3982e681c52443c49d798f1",
    ),
    File(
        "kokoro/voices/bm_george.bin",
        "kokoro",
        "voices/bm_george.bin",
        "c4b235a4c1f2cd3b939fed08b899ce9385638b763f7b73a59616c4fc9bd6c9bc",
    ),
    File(
        "kokoro/voices/bm_lewis.bin",
        "kokoro",
        "voices/bm_lewis.bin",
        "b8f671cef828c30e66fdf0b0756a76bba58f6bb3398cbbf27058642acbcedb97",
    ),
    File(
        "kokoro/q8f16.onnx",
        "kokoro",
        "onnx/model_q8f16.onnx",
        "86c6b85ec428aed04ec2bbf8939dc79085f37877ae2e91308223bb4c51cee1a7",
    ),
    File(
        "moonshine-base/encoder.onnx",
        "moonshine-base",
        "onnx/encoder_model_quantized.onnx",
        "1dd9ab0a7f987113d30affcba5a068d11c8f90fa0223caa3e491ade431ad9751",
    ),
    File(
        "moonshine-base/decoder.onnx",
        "moonshine-base",
        "onnx/decoder_model_merged_quantized.onnx",
        "cc9f3cd6698a369c6008b41aa60aa3fb3322e7f03c9bdf19d8e6b7200afca4f3",
    ),
    File(
        "moonshine-base/tokenizer.json",
        "moonshine-base",
        "tokenizer.json",
        "7b913404bdd039af4756783218af4440bc07fb7d6d8258d677e34f95b3ec416f",
    ),
)

MEASURED = (
    File(
        "kokoro/quantized.onnx",
        "kokoro",
        "onnx/model_quantized.onnx",
        "b84754848aad132d88d7d00e05f1b7d3b051cb616d4bd717fead15fef689747d",
    ),
    File(
        "moonshine-tiny/encoder.onnx",
        "moonshine-tiny",
        "onnx/encoder_model_quantized.onnx",
        "c6fc4b7bc5af75c0591fd157a1f3829b533d18e9769a888fd95a62e470dd4f4a",
    ),
    File(
        "moonshine-tiny/decoder.onnx",
        "moonshine-tiny",
        "onnx/decoder_model_merged_quantized.onnx",
        "eed87831c3a6103534aae7d47a5d485025c659a1323901513961c39fe8a1a367",
    ),
    File(
        "moonshine-tiny/tokenizer.json",
        "moonshine-tiny",
        "tokenizer.json",
        "7b913404bdd039af4756783218af4440bc07fb7d6d8258d677e34f95b3ec416f",
    ),
    File(
        "kokoro/f32.onnx",
        "kokoro",
        "onnx/model.onnx",
        "42bfb526201d91b112b6c473a6e9ef58c4590b514781c60a7ff3d4ffe40c2633",
    ),
    File(
        "kokoro/voices/ef_dora.bin",
        "kokoro",
        "voices/ef_dora.bin",
        "f66ec66bd295acb18372e37008533a9a3228483ccd294e7538d5d9294ac9a532",
    ),
    File(
        "kokoro/voices/em_alex.bin",
        "kokoro",
        "voices/em_alex.bin",
        "27809e9eafdcbcfff90a3016c697568676531de2a2c39cee29c96c7bd6b83e95",
    ),
    File(
        "kokoro/voices/em_santa.bin",
        "kokoro",
        "voices/em_santa.bin",
        "ad43b774e1ca24d05c6161297d8aeb770ac3d29bb95daf516727af5f7d543683",
    ),
    File(
        "moonshine-tiny-f32/encoder.onnx",
        "moonshine-tiny",
        "onnx/encoder_model.onnx",
        "cbbf580f703b2af2137e0f6d14cd87f31cc67bd858bfd8715403a9489982d1a5",
    ),
    File(
        "moonshine-tiny-f32/decoder.onnx",
        "moonshine-tiny",
        "onnx/decoder_model_merged.onnx",
        "4131cef00b62942e9cdef691101f2cc7dbbcd828d71eee8c6c46c28fd051d6cb",
    ),
    File(
        "moonshine-tiny-f32/tokenizer.json",
        "moonshine-tiny",
        "tokenizer.json",
        "7b913404bdd039af4756783218af4440bc07fb7d6d8258d677e34f95b3ec416f",
    ),
    File(
        "moonshine-base-f32/encoder.onnx",
        "moonshine-base",
        "onnx/encoder_model.onnx",
        "153e128e7abd64a74ee47f2c3f585c3171c4d46cbb368b032827934c4e01e779",
    ),
    File(
        "moonshine-base-f32/decoder.onnx",
        "moonshine-base",
        "onnx/decoder_model_merged.onnx",
        "58778763ca8438963190244d6b26572bdca2cedec56a4b91e828f3f2d69ef3c5",
    ),
    File(
        "moonshine-base-f32/tokenizer.json",
        "moonshine-base",
        "tokenizer.json",
        "7b913404bdd039af4756783218af4440bc07fb7d6d8258d677e34f95b3ec416f",
    ),
    File(
        "whisper-tiny.en/encoder.onnx",
        "whisper-tiny.en",
        "onnx/encoder_model_quantized.onnx",
        "e93ec822f16a8fd264e7de972ad17d615ea7334b75a52d54c50c2e18dd503a25",
    ),
    File(
        "whisper-tiny.en/decoder.onnx",
        "whisper-tiny.en",
        "onnx/decoder_model_merged_quantized.onnx",
        "c0592d0749413c960569e1c7fb806b060d5d18f3ebad4a95cbf9a77dc6e9be52",
    ),
    File(
        "whisper-tiny.en/tokenizer.json",
        "whisper-tiny.en",
        "tokenizer.json",
        "5eb60cec1e77aeeb6869a2bb5a8e01a84c3fe5d072d75369343021fe6f5310d0",
    ),
    File(
        "whisper-tiny.en-f32/encoder.onnx",
        "whisper-tiny.en",
        "onnx/encoder_model.onnx",
        "8c361b9430a5ef6619ee64b7fe06c725df19f36d508cc8b847064b34a888a3fe",
    ),
    File(
        "whisper-tiny.en-f32/decoder.onnx",
        "whisper-tiny.en",
        "onnx/decoder_model_merged.onnx",
        "33581ce4a48f9a59dad036a3939a24f290e0756e05387b977fe6f613460b495e",
    ),
    File(
        "whisper-tiny.en-f32/tokenizer.json",
        "whisper-tiny.en",
        "tokenizer.json",
        "5eb60cec1e77aeeb6869a2bb5a8e01a84c3fe5d072d75369343021fe6f5310d0",
    ),
    File(
        "whisper-base.en/encoder.onnx",
        "whisper-base.en",
        "onnx/encoder_model_quantized.onnx",
        "6e8001198c490bbae018c0044f630c2915efb826bad957006ce36152d0ab2a10",
    ),
    File(
        "whisper-base.en/decoder.onnx",
        "whisper-base.en",
        "onnx/decoder_model_merged_quantized.onnx",
        "dd4761a3f7add26afda3512abff4706920404c2517e85a9f2ff090b0c0987909",
    ),
    File(
        "whisper-base.en/tokenizer.json",
        "whisper-base.en",
        "tokenizer.json",
        "5eb60cec1e77aeeb6869a2bb5a8e01a84c3fe5d072d75369343021fe6f5310d0",
    ),
    File(
        "whisper-base.en-f32/encoder.onnx",
        "whisper-base.en",
        "onnx/encoder_model.onnx",
        "1cc86302d480b061452d348638064383ab41b6f3333ddd0e423532d14edaf535",
    ),
    File(
        "whisper-base.en-f32/decoder.onnx",
        "whisper-base.en",
        "onnx/decoder_model_merged.onnx",
        "e98d168e2d82e7fb4fabcceabc4ec8ef986c864ddd5fc66ff3ef1410cd2c5cff",
    ),
    File(
        "whisper-base.en-f32/tokenizer.json",
        "whisper-base.en",
        "tokenizer.json",
        "5eb60cec1e77aeeb6869a2bb5a8e01a84c3fe5d072d75369343021fe6f5310d0",
    ),
)

# The small Kokoro builds use one operator only Microsoft's runtime has, `FusedMatMul`: A turned on
# its side, times B. `RTen` does not run it. The standard `Einsum` does the same, so it takes its
# place, padded with a comment to the same length. The table's hashes are of the result.
FUSED = (
    b'"\x0bFusedMatMul*\x12\n\x0btransBatchB\x18\x00\xa0\x01\x02*\x12\n\x0btransBatchA\x18\x00\xa0\x01\x02'
    b"*\r\n\x06transB\x18\x00\xa0\x01\x02*\x0f\n\x05alpha\x15\x00\x00\x80?\xa0\x01\x01"
    b"*\r\n\x06transA\x18\x01\xa0\x01\x02:\rcom.microsoft"
)
EINSUM = b'"\x06Einsum*\x1a\n\x08equation"\x0bbij,ik->bjk\xa0\x01\x03'
PADDING = len(FUSED) - len(EINSUM) - 2
STANDARD = EINSUM + bytes([0x32, PADDING]) + b"-" * PADDING


# Kokoro takes the angle of a spectrum that is empty where nobody speaks: 0 / 0, which only the
# rounding of Microsoft's runtime avoids. The first sample of the spectrum's window, a zero, becomes
# 0.00001 (100 dB under the voice), so no angle is without a value. Its first six samples, in the
# full-size build's numbers and in half of them:
WINDOWS = (
    ("<f", bytes.fromhex("00000000f678c83c0d91c33dd00d533e43e4b03e0000003f")),
    ("<e", bytes.fromhex("000044261d2e983287350038")),
)


def inputs(*names: str) -> bytes:
    """A node's inputs, as an ONNX file writes them."""
    paths = [f"/decoder/decoder/generator/{name}_output_0".encode() for name in names]
    return b"".join(bytes([0x0A, len(path)]) + path for path in paths)


# The angle of a negative number is +180 degrees, and -180 only when its imaginary part is under
# zero. The export asks "over zero?" instead, so an exact zero, which `RTen` gives and the rounding
# of Microsoft's runtime hides, got -180: a whistle at 4800 and 9600 Hz behind every voice. The
# same nodes with their inputs in another order ask "under zero?".
ANGLE = (
    # imaginary > 0, now 0 > imaginary
    (inputs("Gather_5", "Constant_20"), inputs("Constant_20", "Gather_5")),
    # then angle + 180, else angle - 180: now the other way round
    (inputs("Greater", "Add_1", "Sub"), inputs("Greater", "Sub", "Add_1")),
)


def adapt(kokoro: Path) -> None:
    """Make a Kokoro build run on `RTen`; its size stays the same."""
    model = kokoro.read_bytes().replace(FUSED, STANDARD)
    for exported, right in ANGLE:
        model = model.replace(exported, right)
    for number, window in WINDOWS:
        first = struct.pack(number, 1e-5)
        model = model.replace(window, first + window[len(first) :])
    kokoro.write_bytes(model)


def sha256(path: Path) -> str:
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def fetch(file: File, dest: Path) -> None:
    target = dest / file.name
    if target.is_file() and sha256(target) == file.sha256:
        return
    target.parent.mkdir(parents=True, exist_ok=True)
    repository, revision = REPOSITORIES[file.repository]
    url = f"https://huggingface.co/{repository}/resolve/{revision}/{file.path}"
    partial = target.with_name(target.name + ".partial")
    with urllib.request.urlopen(url, timeout=60) as answer, partial.open("wb") as out:
        while block := answer.read(BLOCK):
            out.write(block)
    if file.name.startswith("kokoro/") and file.name.endswith(".onnx"):
        adapt(partial)
    if (found := sha256(partial)) != file.sha256:
        partial.unlink()
        raise SystemExit(f"{url}: SHA-256 {found}, expected {file.sha256}")
    partial.replace(target)
    print(file.name)


def main() -> None:
    parser = argparse.ArgumentParser(description=(__doc__ or "").partition("\n")[0])
    parser.add_argument("dest", type=Path)
    parser.add_argument("--all", action="store_true", help="also what only the measurement needs")
    args = parser.parse_args()
    files = SHIPPED + (MEASURED if args.all else ())
    with ThreadPoolExecutor(max_workers=6) as pool:
        for _ in pool.map(lambda file: fetch(file, args.dest), files):
            pass


if __name__ == "__main__":
    main()
