"""`scripts/measure_api.py`: how long each api takes to start, the memory it holds, and the two
latencies of a spoken turn, Python's api against Rust's, against the same fake model servers
(`just measure`).

What runs here:
- The pure parts are called directly: `rss_kib` on a `/proc/<pid>/status` text, `summary`,
  `markdown` on hand-made `Results`, `api_environment`, and `schedule`, the order the script runs
  the apis' starts and conversations in. No api is started for them.
- `FakeProviders` runs for real, in this process, and is asked over `http.client` as an api asks
  it: at the URL `api_environment` gives the api (`VT_LLM_BASE_URL`), naming the model it gives
  (`VT_LLM_MODEL`), each prompt carrying its phrase of `apps/desktop/e2e/wiremock.ts`'s
  `PROMPT_PHRASE`, which these tests read from that file. Every chat is sent with `stream: true`,
  as both apis send every chat (`services/api/src/adapters/openai_chat.rs`). The fakes' events
  and the client's reads are on the same clock, `time.perf_counter_ns()`.
- `test_a_short_run_against_the_rust_api` (`-m measure`) runs the script on the release build,
  `<target_directory>/release/vt-api`, which must be built first: `cargo build --release -p vt-api
  --locked`. It takes about 20 s (one start waits 10 s before its idle memory is read).

Seams beyond the plan's interfaces, which the script provides:
- `FakeProviders()` takes no argument and is a context manager: it serves, on a thread of its
  own, from `__enter__` (which returns it) until `__exit__`.
- Each request's arrival event is named after the prompt it carries, `PROMPT_PHRASE`'s key:
  `conversation`, `corrections`.
- `schedule(apis, *, rounds, starts, work_root) -> Sequence[Step]`: every start and conversation
  of a run, in the order the script runs them, for the `--api` names in their order.
  `Step(api, kind, work_dir)`: `kind` is `"warm-up"`, `"start"` (a measured start) or
  `"conversation"`; `work_dir` is the folder of that api's database, under `work_root`, which the
  script gives to `api_environment`.
- `Results(**fields)`: by keyword, the fields of its JSON; the samples are lists, `machine` is a
  JSON object.
- `summary`'s quartiles are `statistics.quantiles(values, n=4, method="inclusive")`'s, and one
  value is a summary too (a run of `--starts 1`).
- The chunk that ends the reply's first sentence is the one that brings its full stop and the
  white space after it: the api cuts a sentence only there
  (`services/api/src/realtime/sentences.rs`), so `first_sentence` is when the api can speak it.

Plan: milestone 5, Task 8 ("The measurements, Python against Rust").
"""

import http.client
import itertools
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import time
from collections import Counter
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

import measure_api
import pytest

REPO = Path(__file__).resolve().parents[2]
WIREMOCK = REPO / "apps/desktop/e2e/wiremock.ts"
SCRIPT = "scripts/measure_api.py"

# A schedule's kinds of step.
WARM_UP = "warm-up"
START = "start"
CONVERSATION = "conversation"

# Where the fakes are, for the tests that start none, and an api's port.
FAKES = "http://127.0.0.1:47011"
PORT = 47012

# stack.ts's model servers: the chat, speech to text (both), text to speech, pronunciation.
MODEL_SERVERS = (
    "VT_LLM_BASE_URL",
    "VT_STT_BASE_URL",
    "VT_STT_GPU_BASE_URL",
    "VT_TTS_BASE_URL",
    "VT_PRON_BASE_URL",
)
DATABASE_URL_PREFIX = "sqlite:///"

# A developer's environment, as `just` passes it with `.env` loaded: none of its `VT_*` may reach
# the api. The keys are obviously not ones.
INHERITED = {
    "PATH": "/usr/local/bin:/usr/bin",
    "HOME": "/home/learner",
    "LANG": "en_GB.UTF-8",
    "VT_LLM_API_KEY": "sk-vt-measure-test-not-a-real-key",
    "VT_SECRET_KEY": "not-a-real-master-key",
    "VT_LLM_BASE_URL": "https://api.provider.invalid/v1",
    "VT_LLM_MODEL": "the-developers-model",
    "VT_KEYRING": "true",
    "VT_LOG_LEVEL": "DEBUG",
    "VT_DATABASE_URL": "sqlite:////home/learner/.local/share/voice-tutor/voice-tutor.db",
    "VT_NOTES_DIR": "/home/learner/Notes",
}

# What the learner said, in the chats sent to the fakes.
LEARNER = "I went to the park yesterday."

# The fake chat flushes the reply's chunks this far apart; the slack is the clock's.
CHUNK_GAP_NS = 20_000_000
SLACK_NS = 1_000_000
# However loaded the machine, the reply is done within its chunks' gaps and this.
LATE_NS = 500_000_000

# The end of a sentence as the api cuts it: terminal punctuation, then white space.
SENTENCE_END = re.compile(r"[.!?]+\s")

# `/proc/<pid>/status` of an api, cut down; `VmHWM` comes before `VmRSS`, as in the real file.
STATUS = """\
Name:\tvt-api
Umask:\t0022
State:\tS (sleeping)
Tgid:\t48213
Ngid:\t0
Pid:\t48213
PPid:\t48190
VmPeak:\t 1203456 kB
VmSize:\t 1187340 kB
VmLck:\t       0 kB
VmPin:\t       0 kB
VmHWM:\t   61848 kB
VmRSS:\t   53212 kB
RssAnon:\t   38004 kB
RssFile:\t   15208 kB
RssShmem:\t       0 kB
VmData:\t  145332 kB
VmStk:\t     136 kB
VmExe:\t   14240 kB
VmLib:\t    5124 kB
VmPTE:\t     292 kB
VmSwap:\t       0 kB
Threads:\t18
"""


def _prompt_phrases() -> dict[str, str]:
    """`PROMPT_PHRASE` of `wiremock.ts`: each prompt's name and its phrase."""
    source = WIREMOCK.read_text(encoding="utf-8")
    block = re.search(r"PROMPT_PHRASE: Record<Prompt, string> = \{\n(.*?)\n\}", source, re.DOTALL)
    assert block, f"no PROMPT_PHRASE in {WIREMOCK}"
    phrases = dict(re.findall(r"^\s*(\w+): '([^']+)',$", block.group(1), re.MULTILINE))
    assert {"conversation", "corrections", "notes"} <= phrases.keys(), phrases
    return phrases


PHRASES = _prompt_phrases()


# ---------------------------------------------------------------- the client


@dataclass(frozen=True)
class Answer:
    """A response as the client read it: each line of its body, with `perf_counter_ns()` just after
    the line was read. `sent_ns` is `perf_counter_ns()` just before the request was sent."""

    status: int
    content_type: str
    lines: list[tuple[int, bytes]]
    sent_ns: int


@dataclass(frozen=True)
class Delta:
    """The text of one server-sent chunk, and when the client read it."""

    at_ns: int
    content: str


def _request(url: str, method: str, path: str, body: object = None) -> Answer:
    """`method path` on the server at `url`, with `body` as JSON when there is one, read line by
    line as it arrives."""
    parts = urlsplit(url)
    assert parts.hostname
    connection = http.client.HTTPConnection(parts.hostname, parts.port, timeout=10)
    try:
        payload = None if body is None else json.dumps(body).encode()
        headers = {} if payload is None else {"Content-Type": "application/json"}
        sent_ns = time.perf_counter_ns()
        connection.request(method, path, body=payload, headers=headers)
        response = connection.getresponse()
        lines: list[tuple[int, bytes]] = []
        while line := response.readline():
            lines.append((time.perf_counter_ns(), line))
        response.close()
        return Answer(response.status, response.getheader("Content-Type") or "", lines, sent_ns)
    finally:
        connection.close()


def _chat_route(fakes_url: str, work_dir: Path) -> tuple[str, str]:
    """Where the api sends its chats, and the model it names: from the environment it gets."""
    env = measure_api.api_environment(
        port=PORT, work_dir=work_dir, fakes_url=fakes_url, inherited={}
    )
    root = urlsplit(env["VT_LLM_BASE_URL"]).path.rstrip("/")
    return f"{root}/chat/completions", env["VT_LLM_MODEL"]


def _chat_body(model: str, prompt: str) -> dict[str, Any]:
    """A chat for `prompt` (a key of `PROMPT_PHRASE`), as the apis send one: streamed, the prompt's
    phrase in the system message, the learner's words in the user's."""
    return {
        "model": model,
        "messages": [
            {"role": "system", "content": f"You are the tutor. {PHRASES[prompt]}. Be brief."},
            {"role": "user", "content": LEARNER},
        ],
        "stream": True,
    }


def _deltas(answer: Answer) -> tuple[list[Delta], bool]:
    """The chunks of text of a Chat Completions event stream, read as both apis read them
    (`choices[].delta.content`), and whether it ended with `data: [DONE]`."""
    deltas: list[Delta] = []
    done = False
    for at_ns, raw in answer.lines:
        line = raw.decode("utf-8").rstrip("\r\n")
        if not line.startswith("data:"):
            continue
        assert not done, f"an event after [DONE]: {line!r}"
        data = line.removeprefix("data:").strip()
        if data == "[DONE]":
            done = True
            continue
        chunk: dict[str, Any] = json.loads(data)
        for choice in chunk["choices"]:
            content = choice["delta"].get("content")
            if content:
                deltas.append(Delta(at_ns, content))
    return deltas, done


def _first_sentence_end(deltas: list[Delta]) -> int:
    """The index of the chunk after which the api can cut the reply's first sentence."""
    text = ""
    for index, delta in enumerate(deltas):
        text += delta.content
        if SENTENCE_END.search(text):
            return index
    raise AssertionError(f"no sentence ends in {text!r}")


def _stderr_lines(capfd: pytest.CaptureFixture[str], *words: str) -> list[str]:
    """The lines on stderr that hold every one of `words`, waiting up to 2 s for one: the fakes
    may write it just after they answer."""
    seen = ""
    deadline = time.monotonic() + 2
    while True:
        seen += capfd.readouterr().err
        lines = [line for line in seen.splitlines() if all(word in line for word in words)]
        if lines or time.monotonic() > deadline:
            return lines
        time.sleep(0.01)


# ---------------------------------------------------------------- the table


def _results(scale: int, cpu: str) -> measure_api.Results:
    """Samples `scale` times a base: each api's figures differ from the others', however rounded."""
    return measure_api.Results(
        start_s=[0.4 * scale, 0.5 * scale, 0.6 * scale],
        idle_rss_kib=[40_000 * scale, 41_000 * scale, 42_000 * scale],
        conversation_peak_rss_kib=[60_000 * scale, 62_000 * scale],
        conversation_hwm_kib=[64_000 * scale, 66_000 * scale],
        to_first_token_request_ms=[3.0 * scale, 4.0 * scale, 5.0 * scale],
        sentence_to_first_audio_ms=[7.0 * scale, 8.0 * scale, 9.0 * scale],
        machine={"cpu": cpu},
    )


def _table(text: str) -> list[list[str]]:
    """The first Markdown table in `text`: its rows, each a list of its cells, stripped."""
    lines = text.splitlines()
    start = next((i for i, line in enumerate(lines) if line.lstrip().startswith("|")), None)
    assert start is not None, f"no Markdown table in:\n{text}"
    rows = itertools.takewhile(lambda line: line.lstrip().startswith("|"), lines[start:])
    return [
        [cell.strip() for cell in row.strip().removeprefix("|").removesuffix("|").split("|")]
        for row in rows
    ]


# ---------------------------------------------------------------- the schedule


def _blocks(steps: Iterable[measure_api.Step]) -> list[tuple[str, list[str]]]:
    """The measured steps (no warm-up), in runs of one api: the api's name, its steps' kinds."""
    measured = (step for step in steps if step.kind != WARM_UP)
    return [
        (api, [step.kind for step in run])
        for api, run in itertools.groupby(measured, key=lambda step: step.api)
    ]


def _without_port(env: Mapping[str, str]) -> dict[str, str]:
    return {name: value for name, value in env.items() if name != "VT_PORT"}


def _database_file(env: Mapping[str, str]) -> Path:
    url = env["VT_DATABASE_URL"]
    assert url.startswith(DATABASE_URL_PREFIX), url
    return Path(url.removeprefix(DATABASE_URL_PREFIX))


# ---------------------------------------------------------------- the machine


def _run(*command: str) -> str:
    done = subprocess.run(  # noqa: S603 (the tests' own commands)
        command, cwd=REPO, capture_output=True, text=True, check=True, timeout=120
    )
    return done.stdout.strip()


def _release_api() -> Path:
    """The release build of the api, in Cargo's target directory (so `CARGO_TARGET_DIR` works)."""
    metadata = json.loads(_run("cargo", "metadata", "--no-deps", "--format-version", "1"))
    exe = ".exe" if sys.platform == "win32" else ""
    binary = Path(metadata["target_directory"]) / "release" / f"vt-api{exe}"
    if not binary.is_file():
        pytest.fail(f"{binary} is missing: run `cargo build --release -p vt-api --locked` first")
    return binary


def _cpu_model() -> str:
    for line in Path("/proc/cpuinfo").read_text(encoding="utf-8").splitlines():
        name, _, value = line.partition(":")
        if name.strip() == "model name":
            return value.strip()
    raise AssertionError("no model name in /proc/cpuinfo")


# ---------------------------------------------------------------- tests


def test_rss_is_read_from_proc_status() -> None:
    assert measure_api.rss_kib(STATUS) == (53212, 61848)

    # This process's own: what it holds now, at most the most it held.
    live = Path("/proc/self/status")
    if live.exists():  # Linux
        rss, hwm = measure_api.rss_kib(live.read_text(encoding="utf-8"))
        assert 0 < rss <= hwm


def test_summary_gives_the_median_quartiles_and_range() -> None:
    # Inclusive quartiles (`statistics.quantiles(method="inclusive")`): the exclusive ones would
    # be 1.5 and 4.5 here, and 2.25 and 6.75 below. The values come in any order.
    odd = measure_api.summary([5.0, 1.0, 4.0, 2.0, 3.0])
    assert (odd.median, odd.q1, odd.q3, odd.low, odd.high, odd.n) == (3.0, 2.0, 4.0, 1.0, 5.0, 5)

    even = measure_api.summary([8.0, 1.0, 7.0, 2.0, 6.0, 3.0, 5.0, 4.0])
    assert even.median == pytest.approx(4.5)
    assert even.q1 == pytest.approx(2.75)
    assert even.q3 == pytest.approx(6.25)
    assert (even.low, even.high, even.n) == (1.0, 8.0, 8)

    # `--starts 1`: one start, still summed up.
    one = measure_api.summary([0.25])
    assert (one.median, one.q1, one.q3, one.low, one.high, one.n) == (
        0.25,
        0.25,
        0.25,
        0.25,
        0.25,
        1,
    )


def test_the_table_puts_each_api_and_baseline_in_a_column() -> None:
    results = {
        "python": _results(1, "the Python run's CPU"),
        "rust": _results(2, "the Rust run's CPU"),
        "python (baseline)": _results(3, "the baseline's CPU"),
    }
    header, separator, *rows = _table(measure_api.markdown(results))

    # A column of what is measured, then one per api, in the order given.
    assert header[1:] == list(results)
    assert len(separator) == len(header)
    assert all(re.fullmatch(r":?-+:?", cell) for cell in separator), separator
    assert all(len(row) == len(header) for row in rows), rows
    # A row at least for each of the six measures, where the three differ.
    assert len([row for row in rows if len(set(row[1:])) == len(results)]) >= 6, rows

    # Each column is its own api's: given in the other order, each row's cells swap with it.
    swapped = _table(measure_api.markdown(dict(reversed(list(results.items())))))
    assert swapped[0][1:] == list(reversed(results))
    assert [[row[0], *reversed(row[1:])] for row in swapped[2:]] == rows


def test_the_api_gets_no_inherited_vt_variable(tmp_path: Path) -> None:
    env = measure_api.api_environment(
        port=PORT, work_dir=tmp_path, fakes_url=FAKES, inherited=INHERITED
    )

    # The rest of the caller's environment, as it was.
    for name in ("PATH", "HOME", "LANG"):
        assert env[name] == INHERITED[name]
    # None of its `VT_*`: the api gets what it would get without them.
    others = {name: value for name, value in INHERITED.items() if not name.startswith("VT_")}
    assert env == measure_api.api_environment(
        port=PORT, work_dir=tmp_path, fakes_url=FAKES, inherited=others
    )
    assert "VT_LLM_API_KEY" not in env
    assert "VT_SECRET_KEY" not in env

    assert env["VT_KEYRING"] == "false"
    assert env["VT_LOG_LEVEL"] == "INFO"
    assert env["VT_HOST"] == "127.0.0.1"
    assert env["VT_PORT"] == str(PORT)

    # Every model server at the fakes: stack.ts's, and any other the environment names.
    servers = {name for name in env if name.startswith("VT_") and name.endswith("_BASE_URL")}
    assert servers >= set(MODEL_SERVERS)
    assert {name: env[name] for name in servers if not env[name].startswith(f"{FAKES}/")} == {}
    # The chat is the environment's provider, which the fakes speak.
    assert env["VT_LLM_PROVIDER"] == "openai_compatible"
    assert env["VT_LLM_MODEL"]


def test_the_apis_alternate_in_rounds(tmp_path: Path) -> None:
    steps = list(measure_api.schedule(["python", "rust"], rounds=3, starts=6, work_root=tmp_path))
    assert {step.kind for step in steps} <= {WARM_UP, START, CONVERSATION}

    # P, R, P, R, P, R: in each round, starts / rounds measured starts and one conversation.
    blocks = _blocks(steps)
    assert [api for api, _ in blocks] == ["python", "rust"] * 3
    assert all(Counter(kinds) == {START: 2, CONVERSATION: 1} for _, kinds in blocks), blocks

    # The defaults, 10 starts in 3 rounds: 10 for each api, spread as evenly as they go.
    uneven = _blocks(
        measure_api.schedule(["python", "rust"], rounds=3, starts=10, work_root=tmp_path)
    )
    assert [api for api, _ in uneven] == ["python", "rust"] * 3
    for name in ("python", "rust"):
        starts = [kinds.count(START) for api, kinds in uneven if api == name]
        assert sum(starts) == 10
        assert max(starts) - min(starts) <= 1, starts
        assert [kinds.count(CONVERSATION) for api, kinds in uneven if api == name] == [1, 1, 1]

    # More apis take their turns the same way, in the order given.
    three = _blocks(measure_api.schedule(["a", "b", "c"], rounds=2, starts=2, work_root=tmp_path))
    assert [api for api, _ in three] == ["a", "b", "c"] * 2


def test_measured_starts_reopen_the_warm_up_database(tmp_path: Path) -> None:
    steps = list(measure_api.schedule(["python", "rust"], rounds=3, starts=6, work_root=tmp_path))

    # Each api's first step is its one warm-up, and every step of it runs on the same folder.
    folders: dict[str, Path] = {}
    for name in ("python", "rust"):
        own = [step for step in steps if step.api == name]
        assert own[0].kind == WARM_UP
        assert [step.kind for step in own].count(WARM_UP) == 1
        assert {step.work_dir for step in own} == {own[0].work_dir}
        assert own[0].work_dir.is_relative_to(tmp_path)
        folders[name] = own[0].work_dir
    # One database per api.
    assert folders["python"] != folders["rust"]

    # Start after start, the same database and the same key: only the port may change.
    work_dir = folders["rust"]
    warm_up = measure_api.api_environment(
        port=PORT, work_dir=work_dir, fakes_url=FAKES, inherited=INHERITED
    )
    measured = measure_api.api_environment(
        port=PORT + 1, work_dir=work_dir, fakes_url=FAKES, inherited=INHERITED
    )
    assert _without_port(measured) == _without_port(warm_up)
    # The warm-up creates the master key, in its file, and the measured starts read it there.
    assert "VT_SECRET_KEY" not in warm_up
    assert Path(warm_up["VT_SECRET_KEY_FILE"]).is_relative_to(work_dir)
    # Nothing of the developer's is touched: the database and the notes are in the folder too.
    assert _database_file(warm_up).is_relative_to(work_dir)
    assert Path(warm_up["VT_NOTES_DIR"]).is_relative_to(work_dir)


def test_the_fake_chat_streams_the_reply_and_records_its_times(tmp_path: Path) -> None:
    with measure_api.FakeProviders() as fakes:
        chat, model = _chat_route(fakes.url, tmp_path)
        answer = _request(fakes.url, "POST", chat, _chat_body(model, "conversation"))
        events = list(fakes.events)

    assert answer.status == 200
    assert answer.content_type.startswith("text/event-stream"), answer.content_type
    deltas, done = _deltas(answer)
    assert done

    # Three sentences and nothing else, in three chunks at least.
    reply = "".join(delta.content for delta in deltas)
    sentences = re.findall(r"\S[^.!?]*[.!?]", reply)
    assert len(sentences) == 3, reply
    assert " ".join(sentences) == reply.strip(), reply
    assert len(deltas) >= 3, deltas

    # Flushed 20 ms apart: the last chunk comes no sooner than that, and not much later.
    last_ns = deltas[-1].at_ns - answer.sent_ns
    assert last_ns >= (len(deltas) - 1) * CHUNK_GAP_NS - SLACK_NS
    assert last_ns <= len(deltas) * CHUNK_GAP_NS + LATE_NS

    # The request's arrival, then the first sentence once the chunk that ends it is flushed:
    # after the chunks before it, and before the next one.
    assert [name for name, _ in events] == ["conversation", "first_sentence"]
    (_, arrived_ns), (_, first_sentence_ns) = events
    assert answer.sent_ns <= arrived_ns <= first_sentence_ns
    ends = _first_sentence_end(deltas)
    assert ends < len(deltas) - 1, "the reply goes on after its first sentence, in later chunks"
    assert first_sentence_ns - arrived_ns >= ends * CHUNK_GAP_NS - SLACK_NS
    assert first_sentence_ns < deltas[ends + 1].at_ns


def test_the_fake_answers_corrections_without_streaming(tmp_path: Path) -> None:
    with measure_api.FakeProviders() as fakes:
        chat, model = _chat_route(fakes.url, tmp_path)
        answer = _request(fakes.url, "POST", chat, _chat_body(model, "corrections"))
        events = list(fakes.events)

    # Asked with `stream: true`, as the apis ask, it is an event stream still: one they can read.
    assert answer.status == 200
    assert answer.content_type.startswith("text/event-stream"), answer.content_type
    deltas, done = _deltas(answer)
    assert done
    # But not streamed: the whole answer at once, in one chunk.
    assert len(deltas) == 1, deltas
    corrections: dict[str, Any] = json.loads(deltas[0].content)
    # No mistakes: the UI says "Looks good".
    assert corrections["items"] == []
    assert isinstance(corrections["corrected"], str)

    # Its arrival, and no first sentence.
    assert [name for name, _ in events] == ["corrections"]
    assert events[0][1] >= answer.sent_ns


def test_an_unexpected_request_is_a_404_reported(
    tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    with measure_api.FakeProviders() as fakes:
        chat, model = _chat_route(fakes.url, tmp_path)
        nowhere = _request(fakes.url, "GET", "/nowhere")
        nowhere_lines = _stderr_lines(capfd, "GET", "/nowhere")
        # The note-taker's call: a chat, but for no prompt of a spoken conversation.
        notes = _request(fakes.url, "POST", chat, _chat_body(model, "notes"))
        notes_lines = _stderr_lines(capfd, "POST", chat)

    assert nowhere.status == 404
    assert nowhere_lines, "no line on stderr for GET /nowhere"
    assert notes.status == 404
    assert notes_lines, f"no line on stderr for the notes' POST {chat}"


def test_a_relative_program_keeps_its_venv(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # `.venv/bin/python` is a link to the base interpreter: Python finds its venv (`pyvenv.cfg`)
    # from the path it is started by, so the link resolved is a Python without `vt_pron`.
    venv_python = tmp_path / ".venv" / "bin" / "python"
    venv_python.parent.mkdir(parents=True)
    venv_python.symlink_to(sys.executable)
    monkeypatch.chdir(tmp_path)

    name, command = measure_api._api("python=.venv/bin/python -m vt_pron")

    # From the api's own folder, the same program: the caller's path made absolute, link kept.
    assert (name, command) == ("python", [str(venv_python), "-m", "vt_pron"])


@pytest.mark.skipif(sys.platform == "win32", reason="the stubs are shell scripts")
def test_just_measure_passes_each_api_as_one_argument(tmp_path: Path) -> None:
    # `just measure --api "NAME=COMMAND"`: the command holds spaces, and reaches the script whole.
    # Stub `cargo` and `uv`, first on PATH, write the arguments they get one per line.
    just = shutil.which("just")
    assert just is not None, "just is not installed"
    stubs = tmp_path / "bin"
    stubs.mkdir()
    for name in ("cargo", "uv"):
        stub = stubs / name
        stub.write_text(
            f'#!/bin/sh\nprintf \'%s\\n\' "$@" > "$ARGV_DIR/{name}"\n', encoding="utf-8"
        )
        stub.chmod(0o755)
    env = {
        **os.environ,
        "PATH": f"{stubs}{os.pathsep}{os.environ['PATH']}",
        "ARGV_DIR": str(tmp_path),
    }

    subprocess.run(  # noqa: S603 (the repository's own recipe, with fixed arguments)
        [just, "--justfile", str(REPO / "justfile"), "measure", "--api", "python=a b -m c"],
        env=env,
        check=True,
        capture_output=True,
        timeout=60,
    )

    uv = (tmp_path / "uv").read_text(encoding="utf-8").splitlines()
    assert uv == [
        "run",
        SCRIPT,
        "--api",
        "rust={target}/release/vt-api",
        "--api",
        "python=a b -m c",
    ]


def test_the_target_directory_may_hold_a_space(monkeypatch: pytest.MonkeyPatch) -> None:
    # `just measure` names the release build `{target}/release/vt-api`; `CARGO_TARGET_DIR` may be
    # any folder.
    monkeypatch.setattr(measure_api, "_target_directory", lambda: "/srv/cargo builds")

    assert measure_api._api("rust={target}/release/vt-api") == (
        "rust",
        ["/srv/cargo builds/release/vt-api"],
    )


@pytest.mark.measure
def test_a_short_run_against_the_rust_api(tmp_path: Path) -> None:
    binary = _release_api()
    out = tmp_path / "out"
    run = subprocess.run(  # noqa: S603 (uv, with the tests' own arguments)
        [  # noqa: S607 (the uv on PATH, as `just` finds it)
            "uv",
            "run",
            SCRIPT,
            "--api",
            f"rust={binary}",
            "--rounds",
            "1",
            "--starts",
            "1",
            "--turns",
            "2",
            "--out",
            str(out),
        ],
        cwd=REPO,
        capture_output=True,
        text=True,
        timeout=600,
        check=False,
    )
    assert run.returncode == 0, f"stdout:\n{run.stdout}\nstderr:\n{run.stderr}"
    results: dict[str, Any] = json.loads((out / "rust.json").read_text(encoding="utf-8"))

    # One measured start (the warm-up is none), one conversation, and its one turn after the
    # warm-up turn: one sample of each.
    for field in (
        "start_s",
        "idle_rss_kib",
        "conversation_peak_rss_kib",
        "conversation_hwm_kib",
        "to_first_token_request_ms",
        "sentence_to_first_audio_ms",
    ):
        samples = results[field]
        assert len(samples) == 1, (field, samples)
        assert all(isinstance(value, int | float) and value > 0 for value in samples), (
            field,
            samples,
        )
    # The most the api held is at least the most it was seen holding.
    assert results["conversation_hwm_kib"][0] >= results["conversation_peak_rss_kib"][0]

    # The machine it ran on, as these tests find it.
    machine = json.dumps(results["machine"])
    for expected in (
        _run("git", "rev-parse", "HEAD"),
        _run("rustc", "-V"),
        platform.release(),
        _cpu_model(),
        platform.python_version(),
    ):
        assert expected in machine, (expected, results["machine"])

    # The table on stdout has the api's column.
    assert "rust" in _table(run.stdout)[0][1:], run.stdout
