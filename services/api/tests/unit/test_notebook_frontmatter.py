"""YAML front matter in the learning folder's Markdown files (spec: "Front matter").

The format is `---\\n<yaml>---\\n<body>`: the body is everything after the closing line, kept
byte for byte. The agent changes only its own keys; every other key and the body are the
learner's.
"""

import pytest
from hypothesis import given, settings
from hypothesis import strategies as st

from vt_api.domain.notebook.frontmatter import (
    FrontMatterError,
    join_front_matter,
    set_keys,
    split_front_matter,
)

LEARNER_NOTE = (
    "---\n"
    "type: session\n"
    "started: '2026-12-01T15:30:12-03:00'\n"
    "mood: good\n"
    "notes: pending\n"
    "notes_attempts: 0\n"
    "notes_error: null\n"
    "---\n"
)
LEARNER_BODY = (
    "\n## Conversation\n\n"
    "**You:** Yesterday I goed to an interview.\n\n"
    "**Tutor:** That sounds exciting!\n\n"
    "My own paragraph, added in Obsidian.  \n"
    "---\n"
    "A rule above, and no newline at the end"
)


def test_split_returns_the_mapping_and_the_body_byte_for_byte() -> None:
    meta, body = split_front_matter(LEARNER_NOTE + LEARNER_BODY)

    assert meta == {
        "type": "session",
        "started": "2026-12-01T15:30:12-03:00",
        "mood": "good",
        "notes": "pending",
        "notes_attempts": 0,
        "notes_error": None,
    }
    assert list(meta) == ["type", "started", "mood", "notes", "notes_attempts", "notes_error"]
    assert body == LEARNER_BODY


@pytest.mark.parametrize(
    "text",
    [
        "",
        "Just a note.\n",
        "# Title\n\n---\na: 1\n---\n",  # a rule later in the file is not front matter
        "--- not front matter\na: 1\n---\n",
    ],
)
def test_split_without_an_opening_line_keeps_the_text(text: str) -> None:
    assert split_front_matter(text) == ({}, text)


@pytest.mark.parametrize("yaml_text", ["- a\n- b\n", "just a string\n", "42\n"])
def test_split_rejects_front_matter_that_is_not_a_mapping(yaml_text: str) -> None:
    with pytest.raises(FrontMatterError) as error:
        split_front_matter(f"---\n{yaml_text}---\nbody\n")

    assert isinstance(error.value, ValueError)
    assert error.value.message


def test_split_front_matter_reports_line() -> None:
    text = (
        "---\n"  # line 1
        "type: progress\n"  # line 2
        "focus: Irregular past\n"  # line 3
        "advice: [Think of the verb first, Read aloud}\n"  # line 4: the `[` is never closed
        "updated: 2026-12-01\n"  # line 5
        "---\n"
        "\nThis space is yours.\n"
    )

    with pytest.raises(FrontMatterError) as error:
        split_front_matter(text)

    assert error.value.line == 4
    assert error.value.message


def test_join_writes_the_format_with_a_safe_dump() -> None:
    text = join_front_matter({"type": "guide", "title": "Guía de entrevistas"}, "\nBody.\n")

    assert text == "---\ntype: guide\ntitle: Guía de entrevistas\n---\n\nBody.\n"


def test_join_keeps_the_key_order() -> None:
    text = join_front_matter({"zeta": 1, "alpha": 2, "mid": 3}, "")

    assert text == "---\nzeta: 1\nalpha: 2\nmid: 3\n---\n"


@pytest.mark.parametrize(
    "value",
    [
        "foo: bar",
        "line one\n---\nevil: true",
        "- a list?",
        "!!python/object:os.system",
        "'quotes' and \"quotes\" and # hashes",
        "",
    ],
)
def test_model_text_never_becomes_yaml(value: str) -> None:
    body = "\n## Conversation\n"
    text = join_front_matter({"type": "session", "title": value}, body)

    assert split_front_matter(text) == ({"type": "session", "title": value}, body)
    assert text.splitlines().count("---") == 2  # an indented `---` inside a value is not a line


def test_set_keys_keeps_body_and_other_keys() -> None:
    text = set_keys(LEARNER_NOTE + LEARNER_BODY, {"notes": "done", "title": "T"})

    meta, body = split_front_matter(text)
    assert meta["mood"] == "good"
    assert meta["notes"] == "done"
    assert meta["title"] == "T"
    assert list(meta) == [
        "type",
        "started",
        "mood",
        "notes",
        "notes_attempts",
        "notes_error",
        "title",
    ]
    assert body == LEARNER_BODY
    assert text.endswith("\n---\n" + LEARNER_BODY)


def test_set_keys_can_write_nested_values_and_null() -> None:
    mistakes = [{"key": "past-simple-irregular", "label": "Irregular past", "examples": ["a"]}]

    text = set_keys(
        LEARNER_NOTE + LEARNER_BODY,
        {"notes_attempts": 1, "notes_error": None, "mistakes": mistakes},
    )

    meta, body = split_front_matter(text)
    assert meta["notes_attempts"] == 1
    assert meta["notes_error"] is None
    assert meta["mistakes"] == mistakes
    assert body == LEARNER_BODY


def test_set_keys_refuses_broken_front_matter() -> None:
    broken = "---\ntitle: [a, b}\n---\nbody\n"

    with pytest.raises(FrontMatterError):
        set_keys(broken, {"notes": "done"})


# ---------------------------------------------------------------- audit: edge cases


@pytest.mark.parametrize(
    "text",
    [
        "---\n---\nbody\n",
        "---\n\n---\nbody\n",
        "---\n# only a comment\n---\nbody\n",
    ],
    ids=["no-lines", "blank-line", "comment-only"],
)
def test_split_reads_empty_front_matter_as_no_keys(text: str) -> None:
    assert split_front_matter(text) == ({}, "body\n")


def test_set_keys_fills_empty_front_matter() -> None:
    assert set_keys("---\n---\nbody\n", {"notes": "done"}) == "---\nnotes: done\n---\nbody\n"


@pytest.mark.parametrize(
    "text",
    ["---\ntype: session\nnotes: pending\n\nMy note.\n", "---\n", "---"],
    ids=["keys-then-body", "opening-line-only", "opening-line-without-newline"],
)
def test_split_without_a_closing_line_is_all_body(text: str) -> None:
    # Obsidian reads it the same way: an opening `---` that is never closed is a rule.
    assert split_front_matter(text) == ({}, text)


def test_set_keys_without_a_closing_line_keeps_the_whole_text() -> None:
    unclosed = "---\ntype: session\nmood: good\n\nMy note.\n"

    text = set_keys(unclosed, {"notes": "done"})

    assert split_front_matter(text) == ({"notes": "done"}, unclosed)
    assert text.endswith(unclosed)


CRLF_NOTE = "---\r\ntype: session\r\nmood: good\r\n---\r\n\r\n## Conversation\r\n\r\nMine.\r\n"
CRLF_BODY = "\r\n## Conversation\r\n\r\nMine.\r\n"


def test_split_reads_crlf_line_endings() -> None:
    meta, body = split_front_matter(CRLF_NOTE)

    assert meta == {"type": "session", "mood": "good"}
    assert body == CRLF_BODY


def test_set_keys_keeps_a_crlf_body_byte_for_byte() -> None:
    text = set_keys(CRLF_NOTE, {"notes": "done"})

    meta, body = split_front_matter(text)
    assert meta == {"type": "session", "mood": "good", "notes": "done"}
    assert body == CRLF_BODY
    assert text.endswith("---\n" + CRLF_BODY)


def test_split_reports_the_file_line_with_crlf() -> None:
    text = "---\r\ntype: progress\r\nadvice: [a, b}\r\nfocus: x\r\n---\r\nbody\r\n"

    with pytest.raises(FrontMatterError) as error:
        split_front_matter(text)

    assert error.value.line == 3
    assert str(error.value) == f"Line 3: {error.value.message}"


def test_split_never_runs_yaml_tags() -> None:
    text = "---\ntitle: !!python/object/apply:os.system ['echo hi']\n---\nbody\n"

    with pytest.raises(FrontMatterError) as error:
        split_front_matter(text)

    assert error.value.line == 2


def test_the_first_closing_line_ends_the_front_matter() -> None:
    meta, body = split_front_matter("---\na: 1\n---\nb: 2\n---\n")

    assert meta == {"a": 1}
    assert body == "b: 2\n---\n"


# PyYAML folds NEL (U+0085) inside a quoted value to a space: a library limit on a character no
# one types, so it stays out of the round trip.
_TEXT = st.text(alphabet=st.characters(exclude_characters="\x85"))
_VALUES = st.recursive(
    st.none() | st.booleans() | st.integers() | _TEXT,
    lambda inner: st.lists(inner, max_size=3) | st.dictionaries(_TEXT, inner, max_size=3),
    max_leaves=8,
)


@settings(max_examples=300, deadline=None)
@given(st.dictionaries(_TEXT.filter(bool), _VALUES, max_size=4), st.text())
def test_join_then_split_round_trips_any_text(meta: dict[str, object], body: str) -> None:
    text = join_front_matter(meta, body)

    assert split_front_matter(text) == (meta, body)


@settings(max_examples=300, deadline=None)
@given(
    st.dictionaries(st.from_regex(r"[a-z_]{1,12}", fullmatch=True), _VALUES, max_size=4),
    st.text(),
    st.dictionaries(st.sampled_from(["notes", "title", "summary", "mistakes"]), _VALUES),
)
def test_set_keys_changes_only_the_given_keys(
    meta: dict[str, object], body: str, updates: dict[str, object]
) -> None:
    text = set_keys(join_front_matter(meta, body), updates)

    new_meta, new_body = split_front_matter(text)
    assert new_body == body
    assert new_meta == {**meta, **updates}
    assert list(new_meta) == [*meta, *(key for key in updates if key not in meta)]


@pytest.mark.parametrize(
    "line",
    [
        "time: 18:30",  # YAML 1.1 reads base 60: re-dumped as `time: 1110`
        "reviewed: no",  # YAML 1.1 reads a bool: re-dumped as `reviewed: false`
        "started: 2026-12-01T15:30:12-03:00",  # as the spec writes it: re-dumped with a space
        "# my own reminder",  # a comment: dropped by the re-dump
    ],
    ids=["clock-time", "yes-no", "unquoted-date", "comment"],
)
def test_set_keys_leaves_the_learners_other_lines_as_written(line: str) -> None:
    # Spec, "Session note": every other key belongs to the learner, and the pass "sets only its
    # own keys". A line the learner wrote must read the same in Obsidian after the pass.
    note = f"---\ntype: session\n{line}\nnotes: pending\n---\n\n## Conversation\n"

    text = set_keys(note, {"notes": "done", "title": "T"})

    assert f"\n{line}\n" in text
    assert split_front_matter(text)[1] == "\n## Conversation\n"


# ---------------------------------------------------------------- audit: the line-by-line edit


@settings(max_examples=300, deadline=None)
@given(
    st.dictionaries(st.from_regex(r"[a-z_]{1,12}", fullmatch=True), _VALUES, max_size=5),
    st.text(),
    st.dictionaries(st.sampled_from(["notes", "title", "summary", "mistakes"]), _VALUES),
)
def test_set_keys_on_a_note_the_code_wrote_is_a_fresh_dump(
    meta: dict[str, object], body: str, updates: dict[str, object]
) -> None:
    text = set_keys(join_front_matter(meta, body), updates)

    assert text == join_front_matter({**meta, **updates}, body)


# Values as a learner (or Obsidian) types them, which a YAML 1.1 re-dump would change.
_LEARNER_VALUES = [
    "18:30",
    "no",
    "yes",
    "0755",
    "1.10",
    "2026-12-01",
    "2026-12-01T15:30:12-03:00",
    "~",
    "'quoted'",
    '"double"',
    "[english, practice]",
    "{a: 1, b: two}",
    "good  # with a comment",
]


@settings(max_examples=200, deadline=None)
@given(
    st.lists(
        st.tuples(
            st.sampled_from(["mood", "time", "reviewed", "tags", "rating", "place", "aliases"]),
            st.sampled_from(_LEARNER_VALUES),
            st.booleans(),
        ),
        unique_by=lambda line: line[0],
        max_size=6,
    ),
    st.dictionaries(st.sampled_from(["notes", "title", "mistakes"]), _VALUES, min_size=1),
)
def test_set_keys_never_rewrites_a_learner_line(
    learner: list[tuple[str, str, bool]], updates: dict[str, object]
) -> None:
    lines = [
        f"{key}: {value}\n" + ("# mine\n" if comment else "") for key, value, comment in learner
    ]
    note = "---\ntype: session\nnotes: pending\n" + "".join(lines) + "---\n\nBody.\n"

    text = set_keys(note, updates)

    for line in lines:
        assert line in text
    meta, body = split_front_matter(text)
    assert meta == {**split_front_matter(note)[0], **updates}
    assert body == "\nBody.\n"


def test_set_keys_replaces_an_agent_list_and_keeps_what_follows() -> None:
    note = (
        "---\n"
        "type: session\n"
        "mistakes:\n"
        "- key: articles\n"
        "  label: Articles\n"
        "# a learner's comment after the list\n"
        "\n"
        "mood: good\n"
        "---\n"
        "\nBody.\n"
    )
    mistakes = [{"key": "past-simple-irregular", "label": "Irregular past", "examples": []}]

    text = set_keys(note, {"mistakes": mistakes})

    assert text == (
        "---\n"
        "type: session\n"
        "mistakes:\n"
        "- key: past-simple-irregular\n"
        "  label: Irregular past\n"
        "  examples: []\n"
        "# a learner's comment after the list\n"
        "\n"
        "mood: good\n"
        "---\n"
        "\nBody.\n"
    )


def test_set_keys_with_no_updates_keeps_the_text() -> None:
    assert set_keys(LEARNER_NOTE + LEARNER_BODY, {}) == LEARNER_NOTE + LEARNER_BODY


def test_set_keys_keeps_the_learners_crlf_lines() -> None:
    text = set_keys(CRLF_NOTE, {"type": "session", "notes": "done"})

    assert "\nmood: good\r\n" in text
    assert split_front_matter(text) == (
        {"type": "session", "mood": "good", "notes": "done"},
        CRLF_BODY,
    )


def test_set_keys_with_cr_only_line_endings() -> None:
    # Old Mac line endings: the last kept line ends in a bare CR, so a newline is added before
    # the new keys.
    note = "---\rnotes: pending\rmood: good\r---\rBody.\r"

    text = set_keys(note, {"notes": "done", "title": "T"})

    assert "mood: good\r" in text
    assert split_front_matter(text) == ({"notes": "done", "mood": "good", "title": "T"}, "Body.\r")


@pytest.mark.parametrize(
    "front_matter",
    [
        "type: session\nmeta: {a: 1,\nb: 2}\nmood: '18:30'\nnotes: pending\n",
        "type: session\ntags: [english,\npractice]\nnotes: pending\n",
        "type: session\n? mood\n: good\nnotes: pending\n",
        "type: session\nbase: &shared\n  level: B1\nother: *shared\nnotes: pending\n",
        '{"type": "session", "mood": "good", "notes": "pending"}\n',
        "type: session\nmood: good\nmood: bad\nnotes: pending\n",
        "  type: session\n  mood: good\n  notes: pending\n",
    ],
    ids=[
        "flow-mapping-over-lines",
        "flow-sequence-over-lines",
        "complex-key",
        "anchor-and-alias",
        "json-object",
        "duplicate-key",
        "indented-mapping",
    ],
)
def test_set_keys_rewrites_a_layout_it_cannot_cut_without_losing_anything(
    front_matter: str,
) -> None:
    note = f"---\n{front_matter}---\n\nMy own paragraph.\n"
    before, _ = split_front_matter(note)

    text = set_keys(note, {"notes": "done", "title": "T"})

    meta, body = split_front_matter(text)
    assert meta == {**before, "notes": "done", "title": "T"}
    assert list(meta)[-1] == "title"
    assert body == "\nMy own paragraph.\n"
    assert text.count("\nnotes:") == 1
