"""`progress.md`: goals, focus and advice in the front matter, the body the learner's (spec:
"`progress.md`").

The Notes pass returns operations, not a new file. The agent adds goals and closes active ones;
it never reopens, retitles or deletes a goal. Focus and advice belong to whoever wrote them last:
a value that differs from what the agent last wrote is the learner's.
"""

from datetime import date, datetime, timedelta, timezone
from typing import Literal

import pytest
from hypothesis import given, settings
from hypothesis import strategies as st
from pydantic import ValidationError

from vt_api.domain.notebook.frontmatter import join_front_matter, split_front_matter
from vt_api.domain.notebook.progress import (
    PROGRESS_BODY,
    AgentWrote,
    BrokenProgressError,
    Goal,
    GoalClose,
    ProgressData,
    ProgressOps,
    apply_progress,
    read_progress,
)

BUENOS_AIRES = timezone(timedelta(hours=-3))
TODAY = date(2026, 12, 1)
NOW = datetime(2026, 12, 1, 15, 53, 10, tzinfo=BUENOS_AIRES)
NOBODY = AgentWrote(focus=None, advice=None)
"""The agent has written no focus and no advice yet."""

LEARNER_BODY = (
    "\nThe api keeps goals, focus and advice in the lines above; this space is yours.\n\n"
    "## My own notes\n\n"
    "- [ ] watch one interview video a week  \n"
    "---\n"
    "A rule above, and no newline at the end"
)


def _file(front: str, body: str = PROGRESS_BODY) -> str:
    """A `progress.md` with this YAML (each line ending in a newline) and this body."""
    return f"---\n{front}---\n{body}"


def _apply(
    text: str | None, ops: ProgressOps | None = None, wrote: AgentWrote = NOBODY
) -> tuple[str, AgentWrote]:
    return apply_progress(text, ops or ProgressOps(), wrote=wrote, today=TODAY, now=NOW)


def _goals(text: str) -> list[tuple[str | None, str, str, date | None]]:
    return [(goal.id, goal.title, goal.status, goal.since) for goal in read_progress(text).goals]


def test_constants() -> None:
    assert PROGRESS_BODY == (
        "\nThe api keeps goals, focus and advice in the lines above; this space is yours.\n"
    )
    assert issubclass(BrokenProgressError, ValueError)


# ---------------------------------------------------------------- reading


def test_read_progress_of_no_file_is_empty() -> None:
    assert read_progress(None) == ProgressData()
    assert read_progress(None).goals == []
    assert read_progress(None).focus is None
    assert read_progress(None).advice == []
    assert read_progress(None).updated is None


def test_read_progress_reads_the_spec_example() -> None:
    text = _file(
        "type: progress\n"
        "goals:\n"
        "  - id: g1\n"
        "    title: Hold a 15-minute job interview in English\n"
        "    status: active        # active | done | dropped\n"
        "    since: 2026-12-01\n"
        "focus: Irregular past forms when telling stories.\n"
        "advice:\n"
        "  - Before each answer, think of the verb's past form first.\n"
        "updated: 2026-12-01T15:53:10-03:00\n"
    )

    data = read_progress(text)

    assert data.type == "progress"
    assert _goals(text) == [("g1", "Hold a 15-minute job interview in English", "active", TODAY)]
    assert data.focus == "Irregular past forms when telling stories."
    assert data.advice == ["Before each answer, think of the verb's past form first."]
    assert data.updated == NOW


def test_progress_plain_string_goal_is_active() -> None:
    # Review Focus 3: a goal typed in Obsidian as a plain string is an active goal with that
    # title, and it does not break the file.
    text = _file('type: progress\ngoals: ["Learn phrasal verbs"]\n')

    data = read_progress(text)

    assert len(data.goals) == 1
    goal = data.goals[0]
    assert goal.title == "Learn phrasal verbs"
    assert goal.status == "active"
    assert goal.id is None
    assert goal.since is None

    written, _ = _apply(text)

    assert _goals(written) == [("g1", "Learn phrasal verbs", "active", TODAY)]


def test_a_plain_string_validates_as_a_goal() -> None:
    assert Goal.model_validate("Learn phrasal verbs") == Goal(title="Learn phrasal verbs")
    data = ProgressData.model_validate({"goals": ["Learn phrasal verbs", {"title": "Order food"}]})
    assert [(goal.title, goal.status) for goal in data.goals] == [
        ("Learn phrasal verbs", "active"),
        ("Order food", "active"),
    ]


@pytest.mark.parametrize("title", ["", "x" * 201])
def test_goal_title_has_1_to_200_characters(title: str) -> None:
    with pytest.raises(ValidationError):
        Goal(title=title)


def test_goal_title_of_200_characters_is_valid() -> None:
    assert Goal(title="x" * 200).title == "x" * 200


# ---------------------------------------------------------------- what counts as broken


def test_progress_broken_yaml_raises_with_line() -> None:
    text = _file("type: progress\ngoals: [\n")

    with pytest.raises(BrokenProgressError) as caught:
        read_progress(text)

    # PyYAML notices the unclosed list on `goals: [` (line 3) or where the YAML ends, on the
    # closing `---` (line 4): either way the line is in the front matter and is known.
    assert caught.value.line in {3, 4}
    assert caught.value.message

    with pytest.raises(BrokenProgressError):
        read_progress(_file("type: progress\ngoals: 3\n"))


@pytest.mark.parametrize(
    "front",
    [
        "type: progress\ngoals: 3\n",  # goals is not a list
        "type: progress\ngoals: Learn phrasal verbs\n",  # a string, not a list
        "type: progress\ngoals:\n  goal: Learn phrasal verbs\n",  # a mapping, not a list
        "type: progress\ngoals: [3]\n",  # a goal neither a mapping nor a string
        "type: progress\ngoals:\n  - [Learn, phrasal verbs]\n",  # a goal that is a list
        "- type\n- progress\n",  # the front matter is not a mapping at all
    ],
)
def test_progress_wrong_types_are_broken(front: str) -> None:
    with pytest.raises(BrokenProgressError):
        read_progress(_file(front))


def test_apply_progress_refuses_a_broken_file() -> None:
    # The agent does not write `progress.md` until the learner fixes it.
    with pytest.raises(BrokenProgressError):
        _apply(_file("type: progress\ngoals: [\n"), ProgressOps(add_goals=["Order food"]))


# ---------------------------------------------------------------- goals


TWO_GOALS = _file(
    "type: progress\n"
    "goals:\n"
    "  - id: g1\n"
    "    title: Hold a 15-minute job interview in English\n"
    "    status: done\n"
    "    since: 2026-11-20\n"
    "  - id: g2\n"
    "    title: Tell stories about my weekend\n"
    "    status: active\n"
    "    since: 2026-11-25\n"
    "focus: Irregular past forms when telling stories.\n"
    "updated: 2026-11-25T10:00:00-03:00\n"
)
"""The learner closed `g1` (`done`) and renamed `g2`, which the agent had added as
"Talk about my weekend"."""


def test_progress_agent_never_reopens_or_retitles() -> None:
    ops = ProgressOps(
        add_goals=["Talk about my weekend"],
        close_goals=[GoalClose(id="g2", status="done"), GoalClose(id="g1", status="dropped")],
    )

    written, _ = _apply(TWO_GOALS, ops)

    assert _goals(written) == [
        ("g1", "Hold a 15-minute job interview in English", "done", date(2026, 11, 20)),
        ("g2", "Tell stories about my weekend", "done", date(2026, 11, 25)),
        ("g3", "Talk about my weekend", "active", TODAY),
    ]
    assert read_progress(written).updated == NOW


def test_progress_drops_operations_on_unknown_goals() -> None:
    ops = ProgressOps(close_goals=[GoalClose(id="g9", status="done")])

    written, _ = _apply(TWO_GOALS, ops)

    assert _goals(written) == _goals(TWO_GOALS)


def test_progress_skips_a_goal_already_there_under_casefold() -> None:
    text = _file("type: progress\ngoals:\n  - id: g1\n    title: Learn phrasal verbs\n")
    ops = ProgressOps(add_goals=["LEARN PHRASAL VERBS", "Order food in a restaurant"])

    written, _ = _apply(text, ops)

    assert [(goal_id, title) for goal_id, title, _, _ in _goals(written)] == [
        ("g1", "Learn phrasal verbs"),
        ("g2", "Order food in a restaurant"),
    ]


def test_progress_fills_in_missing_ids_with_the_first_free_one() -> None:
    text = _file(
        "type: progress\n"
        "goals:\n"
        "  - id: g2\n"
        "    title: Hold a job interview\n"
        "  - Learn phrasal verbs\n"
        "  - title: Order food in a restaurant\n"
        "    status: done\n"
    )

    written, _ = _apply(text)

    assert _goals(written) == [
        ("g2", "Hold a job interview", "active", TODAY),
        ("g1", "Learn phrasal verbs", "active", TODAY),
        ("g3", "Order food in a restaurant", "done", TODAY),
    ]


def test_progress_keeps_the_learners_own_keys() -> None:
    # `extra="allow"`: keys the learner added, at the top or in a goal, survive a write.
    text = _file(
        "type: progress\n"
        "mood: motivated\n"
        "goals:\n"
        "  - id: g1\n"
        "    title: Hold a job interview\n"
        "    why: for my new job\n"
    )

    written, _ = _apply(text, ProgressOps(add_goals=["Order food in a restaurant"]))

    meta, _ = split_front_matter(written)
    assert meta["mood"] == "motivated"
    goals = meta["goals"]
    assert isinstance(goals, list)
    assert goals[0]["why"] == "for my new job"
    assert [goal["title"] for goal in goals] == [
        "Hold a job interview",
        "Order food in a restaurant",
    ]


# ---------------------------------------------------------------- focus and advice


def test_progress_focus_owned_by_learner() -> None:
    agent_wrote_a = AgentWrote(focus="A", advice=None)
    ops = ProgressOps(focus="C")

    learners, wrote = _apply(_file('type: progress\nfocus: "B"\n'), ops, agent_wrote_a)

    assert read_progress(learners).focus == "B"
    assert wrote.focus == "A"

    emptied, wrote = _apply(_file('type: progress\nfocus: ""\n'), ops, agent_wrote_a)

    assert read_progress(emptied).focus == "C"
    assert wrote.focus == "C"


@pytest.mark.parametrize(
    "front",
    [
        'type: progress\nfocus: "A"\n',  # still what the agent wrote
        "type: progress\nfocus: null\n",
        "type: progress\n",  # no focus key at all
    ],
)
def test_progress_agent_sets_a_focus_it_owns(front: str) -> None:
    written, wrote = _apply(
        _file(front), ProgressOps(focus="C"), AgentWrote(focus="A", advice=None)
    )

    assert read_progress(written).focus == "C"
    assert wrote.focus == "C"


def test_progress_without_a_focus_operation_keeps_the_focus() -> None:
    written, wrote = _apply(
        _file('type: progress\nfocus: "A"\n'), ProgressOps(), AgentWrote(focus="A", advice=None)
    )

    assert read_progress(written).focus == "A"
    assert wrote.focus == "A"


def test_progress_a_learners_focus_is_theirs_even_before_the_agent_wrote_one() -> None:
    written, wrote = _apply(_file('type: progress\nfocus: "B"\n'), ProgressOps(focus="C"))

    assert read_progress(written).focus == "B"
    assert wrote.focus is None


def test_progress_advice_owned_by_learner() -> None:
    agent_wrote = AgentWrote(focus=None, advice=("Old tip",))
    ops = ProgressOps(advice=["New tip", "Second tip"])

    learners, wrote = _apply(_file("type: progress\nadvice:\n  - My own tip\n"), ops, agent_wrote)

    assert read_progress(learners).advice == ["My own tip"]
    assert wrote.advice == ("Old tip",)

    agents, wrote = _apply(_file("type: progress\nadvice:\n  - Old tip\n"), ops, agent_wrote)

    assert read_progress(agents).advice == ["New tip", "Second tip"]
    assert wrote.advice == ("New tip", "Second tip")

    emptied, wrote = _apply(_file("type: progress\nadvice: []\n"), ops, agent_wrote)

    assert read_progress(emptied).advice == ["New tip", "Second tip"]
    assert wrote.advice == ("New tip", "Second tip")


def test_progress_ops_limits() -> None:
    ProgressOps(add_goals=["a", "b"], advice=["1", "2", "3", "4", "5"])

    with pytest.raises(ValidationError):
        ProgressOps(add_goals=["a", "b", "c"])
    with pytest.raises(ValidationError):
        ProgressOps(advice=["1", "2", "3", "4", "5", "6"])


# ---------------------------------------------------------------- the file


def test_progress_new_file_body() -> None:
    written, _ = _apply(None)

    assert written.startswith("---\n")
    assert written.endswith(PROGRESS_BODY)
    meta, body = split_front_matter(written)
    assert body == PROGRESS_BODY
    assert meta["type"] == "progress"
    data = read_progress(written)
    assert data.goals == []
    assert data.updated == NOW

    learners = _file("type: progress\ngoals: []\n", LEARNER_BODY)

    rewritten, _ = _apply(learners, ProgressOps(add_goals=["Order food"], focus="Articles."))

    assert split_front_matter(rewritten)[1] == LEARNER_BODY
    assert rewritten.endswith(LEARNER_BODY)


def test_progress_updated_is_written_to_the_second() -> None:
    """`updated` is written without a fraction of a second, as in the spec's example, whatever
    the clock gives: in a new file and in one rewritten."""
    now = NOW.replace(microsecond=23_178)
    learners = _file("type: progress\ngoals: []\n", LEARNER_BODY)

    for text in (None, learners):
        written, _ = apply_progress(
            text, ProgressOps(focus="Articles."), wrote=NOBODY, today=TODAY, now=now
        )

        [line] = [line for line in written.splitlines() if line.startswith("updated:")]
        assert "2026-12-01T15:53:10-03:00" in line
        assert "." not in line
        assert read_progress(written).updated == NOW


def test_progress_new_file_takes_the_agents_operations() -> None:
    ops = ProgressOps(
        add_goals=["Hold a 15-minute job interview in English"],
        focus="Irregular past forms when telling stories.",
        advice=["Before each answer, think of the verb's past form first."],
    )

    written, wrote = _apply(None, ops)

    data = read_progress(written)
    assert _goals(written) == [("g1", "Hold a 15-minute job interview in English", "active", TODAY)]
    assert data.focus == "Irregular past forms when telling stories."
    assert data.advice == ["Before each answer, think of the verb's past form first."]
    assert data.updated == NOW
    assert wrote == AgentWrote(
        focus="Irregular past forms when telling stories.",
        advice=("Before each answer, think of the verb's past form first.",),
    )


def test_progress_model_text_stays_a_value() -> None:
    ops = ProgressOps(add_goals=["Talk about: my job"], focus="Tenses.\n---\nevil: true\n")

    written, _ = _apply(None, ops)

    meta, body = split_front_matter(written)
    assert meta["type"] == "progress"
    assert "evil" not in meta
    assert body == PROGRESS_BODY
    assert read_progress(written).goals[0].title == "Talk about: my job"
    assert read_progress(written).focus == "Tenses.\n---\nevil: true\n"


# ---------------------------------------------------------------- audit: rulings


@pytest.mark.parametrize(
    "goal",
    [
        '  - ""\n',  # an empty plain-string goal
        "  - title: ''\n",
        f"  - title: {'x' * 201}\n",  # one character too long
    ],
)
def test_progress_learner_goal_title_out_of_range_is_broken_with_its_field(goal: str) -> None:
    # Ruling: the plan pins Goal to 1 to 200 characters, so a learner's title outside it makes the
    # file broken, and the error names the field so the learner can find it.
    text = _file(f"type: progress\ngoals:\n{goal}")

    with pytest.raises(BrokenProgressError) as caught:
        read_progress(text)

    assert "goals" in caught.value.message
    assert "title" in caught.value.message
    with pytest.raises(BrokenProgressError):
        _apply(text, ProgressOps(add_goals=["Order food"]))


def test_progress_model_goal_titles_are_trimmed_to_200_and_empty_ones_skipped() -> None:
    ops = ProgressOps(add_goals=["   ", "  " + "x" * 250 + "  "])

    written, _ = _apply(None, ops)

    assert _goals(written) == [("g1", "x" * 200, "active", TODAY)]

    written, _ = _apply(None, ProgressOps(add_goals=["  Order food in a restaurant \n"]))

    assert _goals(written) == [("g1", "Order food in a restaurant", "active", TODAY)]


@pytest.mark.parametrize(
    "front",
    [
        "type: progress\ngoals:\nfocus:\nadvice:\n",  # Obsidian's empty properties: YAML null
        "type: progress\ngoals: null\nadvice: ~\n",
    ],
)
def test_progress_empty_properties_read_as_empty(front: str) -> None:
    data = read_progress(_file(front))

    assert data.goals == []
    assert data.advice == []
    assert data.focus is None

    written, wrote = _apply(_file(front), ProgressOps(add_goals=["Order food"], focus="Articles."))

    assert _goals(written) == [("g1", "Order food", "active", TODAY)]
    assert read_progress(written).focus == "Articles."
    assert wrote.focus == "Articles."


def test_progress_add_goals_skip_closed_goals_and_each_other() -> None:
    # Ruling: a title equal (under casefold) to any goal, closed ones included, or to an
    # earlier title in the same list, is not added again.
    text = _file(
        "type: progress\ngoals:\n"
        "  - id: g1\n    title: Learn phrasal verbs\n    status: done\n    since: 2026-11-20\n"
        "  - id: g2\n    title: Read a novel\n    status: dropped\n    since: 2026-11-21\n"
    )

    written, _ = _apply(text, ProgressOps(add_goals=["LEARN PHRASAL VERBS", "read a NOVEL"]))

    assert _goals(written) == _goals(text)

    written, _ = _apply(text, ProgressOps(add_goals=["Order food", "ORDER FOOD"]))

    assert _goals(written)[2:] == [("g3", "Order food", "active", TODAY)]


# ---------------------------------------------------------------- audit: the learner's edits


def _without_the_first_goal(text: str) -> str:
    """`text` after the learner deletes the first goal's lines in a text editor."""
    lines = text.splitlines(keepends=True)
    goals_at = next(i for i, line in enumerate(lines) if line.startswith("goals:"))
    starts = [i for i, line in enumerate(lines) if i > goals_at and line.lstrip(" ")[:2] == "- "]
    return "".join(lines[: starts[0]] + lines[starts[1] :])  # goals 1 and 2 start these lines


@pytest.mark.parametrize(
    ("text", "ops", "second"),
    [
        (None, ProgressOps(add_goals=["Hold a job interview", "Order food"]), "Order food"),
        (
            _file('type: progress\ngoals: ["Learn phrasal verbs", "Order food"]\n'),
            None,
            "Order food",
        ),
    ],
)
def test_progress_goals_of_the_same_day_are_plain_yaml(
    text: str | None, ops: ProgressOps | None, second: str
) -> None:
    # Bug hunt: two goals given `since=today` share one `date` object, and `safe_dump` writes a
    # shared object as a YAML anchor and alias (`&id001` / `*id001`). Deleting the first goal,
    # which the spec lets the learner do, would then leave an undefined alias: a broken file.
    written, _ = _apply(text, ops)

    front = written.split("---\n")[1]
    assert "&id" not in front
    assert "*id" not in front

    edited = _without_the_first_goal(written)

    assert [goal.title for goal in read_progress(edited).goals] == [second]
    rewritten, _ = _apply(edited, ProgressOps(add_goals=["Read a novel"]))
    assert [goal.title for goal in read_progress(rewritten).goals] == [second, "Read a novel"]


def test_progress_without_its_closing_line_is_broken() -> None:
    # Bug hunt: the learner deleted the closing `---` by mistake. Read as "no front matter",
    # the agent would put a fresh goal list on top, and the goal the learner marked as done
    # would come back as an active one (anti-goal). The file is broken until they fix it.
    text = (
        "---\ntype: progress\ngoals:\n"
        "  - id: g1\n    title: Hold a job interview\n    status: done\n    since: 2026-11-20\n"
        + PROGRESS_BODY
    )

    with pytest.raises(BrokenProgressError):
        read_progress(text)
    with pytest.raises(BrokenProgressError):
        _apply(text, ProgressOps(add_goals=["Hold a job interview"]))


OBSIDIAN_FRONT = (
    "# Edited in Obsidian\n"
    "type: progress\n"
    "tags: [english, learning]\n"
    "aliases:\n"
    "  - My progress\n"
    'goals: ["Learn phrasal verbs"]\n'
    "\n"
    "# my own words, mine to change\n"
    "focus: Articles before vowels   # mine\n"
    "advice:\n"
    "  - Read aloud every day\n"
    "mood: 18:30\n"
    "reviewed: no\n"
    "updated: 2026-11-30T10:00:00-03:00\n"
)
"""Front matter as a learner might leave it in Obsidian: comments, a flow list, extra keys,
values PyYAML would rewrite (`18:30`, `no`), and a focus and advice of their own."""


def test_progress_keeps_an_obsidian_front_matter_as_written() -> None:
    text = _file(OBSIDIAN_FRONT, LEARNER_BODY)
    ops = ProgressOps(add_goals=["Order food"], focus="Past forms.", advice=["New tip"])

    written, wrote = _apply(text, ops)

    meta_lines = written.split("---\n")[1].splitlines(keepends=True)
    kept = [line for line in OBSIDIAN_FRONT.splitlines(keepends=True) if "goals" not in line]
    kept.remove("updated: 2026-11-30T10:00:00-03:00\n")
    assert [line for line in meta_lines if line in kept] == kept  # same lines, same order
    assert split_front_matter(written)[1] == LEARNER_BODY
    assert _goals(written) == [
        ("g1", "Learn phrasal verbs", "active", TODAY),
        ("g2", "Order food", "active", TODAY),
    ]
    data = read_progress(written)
    assert data.focus == "Articles before vowels"
    assert data.advice == ["Read aloud every day"]
    assert data.updated == NOW
    assert wrote == NOBODY  # both fields are the learner's: the agent owns nothing new


def test_progress_a_pass_that_changes_no_goal_keeps_the_goals_lines() -> None:
    # Bug hunt (formatting): the agent rewrites `goals` on every pass, even when no goal
    # changes, so the learner's comments and layout inside the list are lost each time.
    goals = (
        "goals:\n"
        "  # the one that matters\n"
        "  - id: g1\n"
        "    title: Hold a job interview\n"
        "    status: active   # until I get the job\n"
        "    since: 2026-11-20\n"
    )
    text = _file(f"type: progress\n{goals}focus: Articles.\n")

    written, _ = _apply(text, ProgressOps(focus="Past forms."), AgentWrote("Articles.", None))

    assert goals in written
    assert read_progress(written).focus == "Past forms."


def test_progress_crlf_file_reads_after_a_pass() -> None:
    body = "\r\nMy notes, written on Windows.\r\n"
    text = (
        "---\r\ntype: progress\r\ngoals:\r\n  - Learn phrasal verbs\r\nfocus: Mine\r\n---\r\n"
        + body
    )

    written, _ = _apply(text, ProgressOps(add_goals=["Order food"], focus="Agent's."))

    assert split_front_matter(written)[1] == body
    assert _goals(written) == [
        ("g1", "Learn phrasal verbs", "active", TODAY),
        ("g2", "Order food", "active", TODAY),
    ]
    assert read_progress(written).focus == "Mine"


def test_progress_ownership_across_passes() -> None:
    # The agent writes, the learner takes the focus over, then hands it back by emptying it.
    first, wrote = _apply(None, ProgressOps(focus="Articles.", advice=["Tip one"]))
    assert wrote == AgentWrote("Articles.", ("Tip one",))

    learners = first.replace("focus: Articles.\n", "focus: My own focus\n")
    second, wrote = _apply(learners, ProgressOps(focus="Past forms.", advice=["Tip two"]), wrote)

    assert read_progress(second).focus == "My own focus"
    assert read_progress(second).advice == ["Tip two"]
    assert wrote == AgentWrote("Articles.", ("Tip two",))

    emptied = second.replace("focus: My own focus\n", "focus:\n")
    third, wrote = _apply(emptied, ProgressOps(focus="Word order."), wrote)

    assert read_progress(third).focus == "Word order."
    assert read_progress(third).advice == ["Tip two"]
    assert wrote == AgentWrote("Word order.", ("Tip two",))


def test_progress_never_closes_a_goal_given_its_id_in_this_pass() -> None:
    # Bug hunt: ids are assigned after the model answered, so a close operation can only mean a
    # goal the model saw with that id. Here the model saw `g1` and asked to close it; by the
    # time the code re-reads the file, the learner has deleted `g1` and typed a new goal with no
    # id, which now gets `g1`. Closing it would mark the learner's brand-new goal as done.
    learners_now = _file('type: progress\ngoals: ["Learn phrasal verbs"]\n')
    stale = ProgressOps(close_goals=[GoalClose(id="g1", status="done")])

    written, _ = _apply(learners_now, stale)

    assert _goals(written) == [("g1", "Learn phrasal verbs", "active", TODAY)]

    # The same for a goal the pass adds itself: it is never closed in the pass that adds it.
    added = ProgressOps(add_goals=["Order food"], close_goals=[GoalClose(id="g1", status="done")])

    written, _ = _apply(None, added)

    assert _goals(written) == [("g1", "Order food", "active", TODAY)]


# ---------------------------------------------------------------- audit: any pass


_TITLES = ["Learn phrasal verbs", "Order food", "Hold a job interview", "Read a novel"]


@settings(max_examples=200, deadline=None)
@given(
    goals=st.lists(
        st.tuples(
            st.sampled_from(_TITLES),
            st.sampled_from(["active", "done", "dropped"]),
            st.sampled_from([None, "g1", "g2", "g3", "mine"]),
        ),
        max_size=5,
    ),
    add=st.lists(st.sampled_from([*_TITLES, "talk about MY weekend", "  "]), max_size=2),
    close=st.lists(
        st.tuples(
            st.sampled_from(["g1", "g2", "g3", "g4", "g6", "mine"]),
            st.sampled_from(["done", "dropped"]),
        ),
        max_size=3,
    ),
)
def test_any_pass_keeps_every_goal_the_learner_wrote(
    goals: list[tuple[str, str, str | None]],
    add: list[str],
    close: list[tuple[str, Literal["done", "dropped"]]],
) -> None:
    # The anti-goal as a property: whatever the model asks, no goal is removed, retitled or
    # reopened, a closed goal stays closed, and the learner's body is untouched.
    front = {
        "type": "progress",
        "goals": [
            {"title": title, "status": status, **({"id": goal_id} if goal_id else {})}
            for title, status, goal_id in goals
        ],
    }
    text = join_front_matter(front, LEARNER_BODY)
    ops = ProgressOps(add_goals=add, close_goals=[GoalClose(id=i, status=s) for i, s in close])

    written, _ = _apply(text, ops)

    assert split_front_matter(written)[1] == LEARNER_BODY
    after = read_progress(written).goals
    assert len(after) >= len(goals)
    closing = {goal_id for goal_id, _ in close}
    for (title, status, goal_id), goal in zip(goals, after, strict=False):
        assert goal.title == title
        assert goal.id is not None
        if goal_id is not None:
            assert goal.id == goal_id
        if goal.status != status:
            assert status == "active"
            assert goal.id in closing
    before = {title.casefold() for title, _, _ in goals}
    for goal in after[len(goals) :]:
        assert goal.since == TODAY
        assert goal.title.casefold() not in before
        assert goal.title == goal.title.strip()
    assert len({goal.title.casefold() for goal in after[len(goals) :]}) == len(after) - len(goals)
