import pytest

from vt_api.domain.speech import (
    CATALOG,
    DEFAULT_GPU_MODEL,
    KOKORO_ALIAS,
    KOKORO_MMPROJ_FILE,
    KOKORO_MODEL_FILE,
    LOCAL_BASE_Q8,
    LOCAL_VOICE,
    CatalogEntry,
    SpeechSettingsError,
    catalog,
    entry,
    entry_for,
    single_file_repos,
    split_model_id,
    transcription_timeout_s,
)

DEFAULT_STT = "Systran/faster-distil-whisper-small.en"
DEFAULT_TTS = "speaches-ai/Kokoro-82M-v1.0-ONNX"
SMALL_Q8 = "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin"


def test_catalog_lists_the_curated_models_in_order() -> None:
    assert [e.key for e in catalog("recognition", DEFAULT_STT)] == [
        "whisper-tiny-en",
        "whisper-base-en",
        "distil-whisper-small-en",
        "whisper-small-en",
        "distil-whisper-medium-en",
        "whisper-medium-en",
        "distil-whisper-large-v3",
        "whisper-large-v3-turbo",
    ]
    voices = catalog("voice", DEFAULT_TTS)
    assert [e.key for e in voices] == [
        "kokoro",
        "kokoro-int8",
        "piper-lessac",
        "piper-ryan",
        "piper-alba",
        "piper-alan",
    ]
    assert [e.model_id for e in voices] == [
        "speaches-ai/Kokoro-82M-v1.0-ONNX",
        "speaches-ai/Kokoro-82M-v1.0-ONNX-int8",
        "speaches-ai/piper-en_US-lessac-medium",
        "speaches-ai/piper-en_US-ryan-medium",
        "speaches-ai/piper-en_GB-alba-medium",
        "speaches-ai/piper-en_GB-alan-medium",
    ]


def test_piper_entries_ask_for_the_output_rate() -> None:
    piper = [e for e in CATALOG if e.key.startswith("piper-")]

    assert len(piper) == 4
    assert all(e.sample_rate_hz == 24000 for e in piper)
    assert all(e.sample_rate_hz is None for e in CATALOG if e.key.startswith("kokoro"))


def test_an_unknown_default_is_added_from_configuration() -> None:
    models = catalog("recognition", "acme/whisper-x")

    assert models[-1].model_id == "acme/whisper-x"
    assert models[-1].key.startswith("configured-")
    assert len({e.key for e in models}) == len(models)
    assert entry(models[-1].key) is None


def test_a_listed_default_is_not_duplicated() -> None:
    assert len(catalog("recognition", DEFAULT_STT)) == 8


def test_speaches_lists_only_its_own_models() -> None:
    speaches = catalog("recognition", DEFAULT_STT) + catalog("voice", DEFAULT_TTS)

    assert {e.engine for e in speaches} == {"openai"}


def test_the_gpu_catalog_lists_whisper_cpp_files() -> None:
    gpu = catalog("recognition", SMALL_Q8, "whispercpp")

    assert [(e.key, e.model_id, e.label, e.hint, e.approx_mb, e.english_only) for e in gpu] == [
        (
            "whispercpp-base-en",
            "ggerganov/whisper.cpp/ggml-base.en.bin",
            "Whisper base (English)",
            "Fastest, least accurate",
            148,
            True,
        ),
        (
            "whispercpp-small-en-q8",
            SMALL_Q8,
            "Whisper small (English, 8-bit)",
            "Fast and accurate on a GPU",
            264,
            True,
        ),
        (
            "whispercpp-medium-en-q5",
            "ggerganov/whisper.cpp/ggml-medium.en-q5_0.bin",
            "Whisper medium (English, 5-bit)",
            "More accurate",
            539,
            True,
        ),
        (
            "whispercpp-large-v3-turbo-q5",
            "ggerganov/whisper.cpp/ggml-large-v3-turbo-q5_0.bin",
            "Whisper large v3 turbo (5-bit)",
            "The accurate choice (multilingual)",
            574,
            False,
        ),
        (
            "whispercpp-large-v3-turbo-q8",
            "ggerganov/whisper.cpp/ggml-large-v3-turbo-q8_0.bin",
            "Whisper large v3 turbo (8-bit)",
            "Most accurate; more GPU memory (multilingual)",
            874,
            False,
        ),
        (
            "whispercpp-large-v3-turbo",
            "ggerganov/whisper.cpp/ggml-large-v3-turbo.bin",
            "Whisper large v3 turbo (full)",
            "Full precision; the most GPU memory (multilingual)",
            1625,
            False,
        ),
    ]
    assert {(e.kind, e.engine) for e in gpu} == {("recognition", "whispercpp")}
    assert DEFAULT_GPU_MODEL == SMALL_Q8


def test_an_unknown_gpu_default_is_added_for_its_engine() -> None:
    models = catalog("recognition", "acme/ggml/ggml-tiny.bin", "whispercpp")

    assert (models[-1].key, models[-1].model_id, models[-1].engine) == (
        "configured-ggml-tiny-bin",
        "acme/ggml/ggml-tiny.bin",
        "whispercpp",
    )
    assert len(models) == 7


def test_single_file_repos_hold_the_gpu_models() -> None:
    assert single_file_repos(DEFAULT_GPU_MODEL) == {"ggerganov/whisper.cpp"}
    assert single_file_repos("acme/ggml/ggml-tiny.bin") == {"ggerganov/whisper.cpp", "acme/ggml"}


def test_entries_are_found_by_key_and_by_model_id() -> None:
    assert entry("piper-alan") is entry_for("speaches-ai/piper-en_GB-alan-medium")
    assert entry("nope") is None
    assert entry_for("nope/nope") is None


def test_transcription_timeout_grows_with_the_audio() -> None:
    assert transcription_timeout_s(10) == 60
    assert transcription_timeout_s(300) == 930


def test_a_settings_error_carries_status_and_message() -> None:
    error = SpeechSettingsError(409, "Another download is running.")

    assert (error.status, error.message) == (409, "Another download is running.")
    assert str(error) == "Another download is running."


def test_split_model_id() -> None:
    # `org/name` is a whole repository, `org/name/file.bin` one file of it.
    assert split_model_id("org/name") == ("org/name", None)
    assert split_model_id("org/name/file.bin") == ("org/name", "file.bin")


@pytest.mark.parametrize("model_id", ["a/b/c/d", "a//b", "a", "", "a/b/"])
def test_split_model_id_refuses_what_names_no_model(model_id: str) -> None:
    with pytest.raises(ValueError, match="Not a repo id"):
        split_model_id(model_id)


GPU_KEYS = [
    "whispercpp-base-en",
    "whispercpp-small-en-q8",
    "whispercpp-medium-en-q5",
    "whispercpp-large-v3-turbo-q5",
    "whispercpp-large-v3-turbo-q8",
    "whispercpp-large-v3-turbo",
]
LOCAL_KOKORO = "ggml-org/Kokoro-82M-GGUF"


def test_local_catalog() -> None:
    # Local recognition: today's whisper.cpp files, plus base q8 for slow computers.
    local = catalog("recognition", DEFAULT_GPU_MODEL, "whispercpp", local=True)

    assert sorted(e.key for e in local) == sorted([*GPU_KEYS, "whispercpp-base-en-q8"])
    assert len(local) == 7  # the default is listed, so no "configured-" entry
    assert local.count(LOCAL_BASE_Q8) == 1
    assert {(e.kind, e.engine) for e in local} == {("recognition", "whispercpp")}
    default = next(e for e in local if e.model_id == DEFAULT_GPU_MODEL)
    assert default.key == "whispercpp-small-en-q8"
    assert DEFAULT_GPU_MODEL == "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin"

    # Local voice: Kokoro on llama.cpp, one entry for its two files.
    assert catalog("voice", LOCAL_KOKORO, local=True) == [LOCAL_VOICE]

    # Docker: the lists of today, without the local entries.
    docker_gpu = catalog("recognition", DEFAULT_GPU_MODEL, "whispercpp")
    assert [e.key for e in docker_gpu] == GPU_KEYS
    docker_voices = catalog("voice", "speaches-ai/Kokoro-82M-v1.0-ONNX")
    assert LOCAL_KOKORO not in {e.model_id for e in docker_voices}


def test_local_catalog_entries() -> None:
    base_q8 = CatalogEntry(
        "whispercpp-base-en-q8",
        "recognition",
        "ggerganov/whisper.cpp/ggml-base.en-q8_0.bin",
        "Whisper base (English, q8)",
        "Lightest, for slow computers",
        78,
        True,
        engine="whispercpp",
    )
    voice = CatalogEntry(
        "kokoro", "voice", LOCAL_KOKORO, "Kokoro", "The tutor's voice, on this computer", 258, True
    )

    assert (base_q8, voice) == (LOCAL_BASE_Q8, LOCAL_VOICE)
    # A whole repository, not one file: the voice is two files.
    assert split_model_id(LOCAL_VOICE.model_id) == (LOCAL_KOKORO, None)
    assert (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE) == (
        "Kokoro-82M-F32.gguf",
        "mmproj-Kokoro-82M-F16.gguf",
    )
    assert KOKORO_ALIAS == "kokoro"


def test_the_local_base_model_is_a_single_file_of_a_known_repository() -> None:
    # HfModelFiles must download and remove it as one file, beside its siblings.
    repo, file = split_model_id(LOCAL_BASE_Q8.model_id)

    assert file == "ggml-base.en-q8_0.bin"
    assert repo in single_file_repos(DEFAULT_GPU_MODEL)


def test_local_entries_are_found_by_model_id_but_docker_keys_stay_docker_s() -> None:
    assert entry_for(LOCAL_VOICE.model_id) is LOCAL_VOICE
    assert entry_for(LOCAL_BASE_Q8.model_id) is LOCAL_BASE_Q8
    # The key "kokoro" names both voices; looked up alone it is still Docker's (Speaches).
    kokoro = entry("kokoro")
    assert kokoro is not None
    assert kokoro.model_id == "speaches-ai/Kokoro-82M-v1.0-ONNX"


def test_an_unknown_local_default_is_added_for_whisper_cpp() -> None:
    models = catalog("recognition", "acme/ggml/ggml-tiny.bin", local=True)

    assert (models[-1].model_id, models[-1].engine) == ("acme/ggml/ggml-tiny.bin", "whispercpp")
    assert len(models) == 8
    assert {e.engine for e in models} == {"whispercpp"}
