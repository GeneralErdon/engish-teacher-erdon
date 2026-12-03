"""Search by name and by content (spec: "Search").

Matching ignores case and accents and finds substrings, from 2 characters on. Name matches
come first, then content matches; at most 50 results, each with at most 2 snippets of about
120 characters around the match. A snippet is three parts, `before`, `match` and `after`, and
the match is the text as the note wrote it.
"""

import pytest

from vt_api.domain.library.search import Hit, fold, search

PHRASAL = (
    "guides/phrasal.md",
    "Phrasal verbs",
    "Phrasal verbs join a verb and a particle, and the pair means something new to learn. "
    "Every weekday I get up early, and on Sundays I sleep until the sun is high over the hills.",
)
TOGETHER = ("sessions/a.md", "Get together", "We talked about the weekend and a film.")
FILLER = "and so on " * 15  # 150 characters with no match


def _contiguous(text: str, snippet: tuple[str, str, str]) -> bool:
    before, match, after = snippet
    return before + match + after in text


# ---------------------------------------------------------------- folding


@pytest.mark.parametrize(
    ("text", "folded"),
    [("Guía", "guia"), ("ÑANDÚ", "nandu"), ("Get", "get"), ("Straße", "strasse"), ("", "")],
)
def test_fold_ignores_case_and_accents(text: str, folded: str) -> None:
    assert fold(text) == folded


# ---------------------------------------------------------------- matching and order


def test_name_matches_come_first_then_content() -> None:
    results = search("GET", [PHRASAL, TOGETHER])

    assert [(hit.path, hit.title, hit.name_match) for hit in results] == [
        ("sessions/a.md", "Get together", True),
        ("guides/phrasal.md", "Phrasal verbs", False),
    ]
    assert results[0].snippets == ()  # its text has no "get"


def test_a_snippet_is_the_text_around_the_match_as_written() -> None:
    [hit] = search("GET", [PHRASAL])
    text = PHRASAL[2]

    assert isinstance(hit, Hit)
    assert len(hit.snippets) == 1
    before, match, after = hit.snippets[0]
    assert match == "get"
    assert _contiguous(text, hit.snippets[0])
    assert text[: text.index("get")].endswith(before)
    assert text[text.index("get") + 3 :].startswith(after)
    # Over 60 characters stand on each side of the match: both sides are cut near 60.
    assert 40 <= len(before) <= 60
    assert 40 <= len(after) <= 60


def test_a_short_text_is_whole_in_its_snippet() -> None:
    [hit] = search("film", [TOGETHER])

    assert hit.snippets == (("We talked about the weekend and a ", "film", "."),)


@pytest.mark.parametrize("query", ["guia", "GUÍA", "Guía"])
def test_search_ignores_accents_both_ways(query: str) -> None:
    note = ("notes/plan.md", "Plan", "Mi Guía de entrevistas, para repasar.")

    [hit] = search(query, [note])

    assert hit.name_match is False
    assert hit.snippets == (("Mi ", "Guía", " de entrevistas, para repasar."),)


def test_an_accented_title_matches_by_name() -> None:
    [hit] = search("guia", [("notes/x.md", "Guía #2", "Nada que ver.")])

    assert (hit.path, hit.title, hit.name_match) == ("notes/x.md", "Guía #2", True)


def test_the_match_maps_back_after_a_letter_that_folds_longer() -> None:
    # "ß" folds to "ss": the folded text is longer than the note's, yet the snippet shows the
    # note's own characters around the match.
    text = "Die Straße führt zur Guía."

    [hit] = search("guia", [("notes/de.md", "Deutsch", text)])

    assert hit.snippets == (("Die Straße führt zur ", "Guía", "."),)


# ---------------------------------------------------------------- the caps


@pytest.mark.parametrize("query", ["", "g", "G", "é"])
def test_a_query_under_2_characters_finds_nothing(query: str) -> None:
    assert search(query, [PHRASAL, TOGETHER]) == []


def test_at_most_50_results() -> None:
    notes = [(f"notes/n{i}.md", f"Note {i}", "I get up early.") for i in range(60)]

    assert len(search("get", notes)) == 50


def test_at_most_2_snippets_per_note() -> None:
    text = FILLER + "I get up. " + FILLER + "You get on. " + FILLER + "We get off. " + FILLER

    [hit] = search("get", [("notes/a.md", "Drills", text)])

    assert len(hit.snippets) == 2
    for snippet in hit.snippets:
        assert snippet[1] == "get"
        assert _contiguous(text, snippet)


def test_nothing_matches() -> None:
    assert search("zebra", [PHRASAL, TOGETHER]) == []


# ---------------------------------------------------------------- audit: folding


@pytest.mark.parametrize(
    ("text", "folded"),
    [
        ("İstanbul", "istanbul"),  # a dotted capital I: no dot left over
        ("¿Qué TAL?", "¿que tal?"),  # signs stay
        ("ﬁn", "fin"),  # a ligature opens up
        ("Guía", "guia"),  # an accent written as its own character
        ("ÅNGSTRÖM", "angstrom"),
    ],
)
def test_fold_audit(text: str, folded: str) -> None:
    assert fold(text) == folded
    assert fold(folded) == folded


# ---------------------------------------------------------------- audit: the query


@pytest.mark.parametrize("query", ["  get  ", "\tget\n", "GET "])
def test_spaces_around_the_query_are_ignored(query: str) -> None:
    assert search(query, [PHRASAL, TOGETHER]) == search("get", [PHRASAL, TOGETHER])


@pytest.mark.parametrize("query", ["   ", " g ", "\té\n"])
def test_the_2_characters_are_counted_after_trimming(query: str) -> None:
    assert search(query, [PHRASAL, TOGETHER]) == []


@pytest.mark.parametrize(
    ("query", "path", "snippet"),
    [
        ("ß", "notes/de.md", ("Die Stra", "ß", "e und die Strasse.")),
        ("ﬁ", "notes/f.md", ("Le ", "fi", "n.")),
    ],
    ids=["sharp s", "ligature"],
)
def test_one_character_that_folds_to_two_is_searched(
    query: str, path: str, snippet: tuple[str, str, str]
) -> None:
    # Global Constraints: "Search starts at 2 characters after folding".
    notes = [
        ("notes/de.md", "Deutsch", "Die Straße und die Strasse."),
        ("notes/f.md", "F", "Le fin."),
    ]

    [hit] = search(query, notes)

    assert (hit.path, hit.snippets) == (path, (snippet,))


def test_a_decomposed_query_finds_a_composed_text() -> None:
    [hit] = search("Guía", [("notes/a.md", "Plan", "Mi Guía.")])

    assert hit.snippets == (("Mi ", "Guía", "."),)


# ---------------------------------------------------------------- audit: where the match is


@pytest.mark.parametrize(
    ("text", "snippet"),
    [
        ("Get up early.", ("", "Get", " up early.")),
        ("I have to get", ("I have to ", "get", "")),
        ("GET", ("", "GET", "")),
        ("I get\nup early.", ("I ", "get", "\nup early.")),
    ],
    ids=["first", "last", "the whole text", "before a line break"],
)
def test_a_match_at_the_edges_of_the_text(text: str, snippet: tuple[str, str, str]) -> None:
    [hit] = search("get", [("notes/a.md", "Drills", text)])

    assert hit.snippets == (snippet,)


def test_overlapping_matches_give_one_snippet() -> None:
    [hit] = search("aa", [("notes/a.md", "Sounds", "aaaa")])

    assert hit.snippets == (("", "aa", "aa"),)


def test_adjacent_matches_show_in_one_snippet() -> None:
    # The second "get" stands in the first snippet's text: it is not shown twice.
    [hit] = search("get", [("notes/a.md", "Drills", "getget get")])

    assert hit.snippets == (("", "get", "get get"),)


def test_both_sides_are_cut_in_the_notes_own_characters() -> None:
    # Each "ß" is two folded characters: the sides are measured in the note's characters.
    text = "ß" * 100 + "get" + "ß" * 100

    [hit] = search("get", [("notes/a.md", "Drills", text)])

    assert hit.snippets == (("ß" * 60, "get", "ß" * 60),)


def test_snippets_are_as_wide_as_asked() -> None:
    text = FILLER + "I get up. " + FILLER + "You get on. " + FILLER

    [hit] = search("get", [("notes/a.md", "Drills", text)], per_note=3, width=20)

    assert len(hit.snippets) == 2  # the 2 matches the text holds
    for before, match, after in hit.snippets:
        assert match == "get"
        assert len(before) == len(after) == 10


def test_a_match_keeps_its_decomposed_accent() -> None:
    # A note written with decomposed accents (`e` + U+0301, as some macOS apps save): the
    # matched word is shown whole, with its accent, not split before the accent.
    text = "Un café solo."

    [hit] = search("café", [("notes/a.md", "Bar", text)])

    assert hit.snippets == (("Un ", "café", " solo."),)


COMPOSED = "café"
DECOMPOSED = "café"


@pytest.mark.parametrize("query", ["cafe", "CAFÉ", COMPOSED, DECOMPOSED])
def test_one_note_with_both_forms_of_an_accent_shows_each_as_written(query: str) -> None:
    # The same word, written composed and then decomposed (pasted from two apps), far apart in
    # one note: whatever form the query has, both are found, each shown in the note's own form.
    text = FILLER + f"Un {COMPOSED} solo. " + FILLER + f"Otro {DECOMPOSED} doble. " + FILLER

    [hit] = search(query, [("notes/a.md", "Bar", text)])

    assert [match for _, match, _ in hit.snippets] == [COMPOSED, DECOMPOSED]
    for snippet in hit.snippets:
        assert _contiguous(text, snippet)


def test_both_sides_are_cut_in_the_notes_own_characters_when_accents_fold_away() -> None:
    # Each decomposed "é" is two of the note's characters but one folded one: the folded text is
    # shorter than the note's, and the sides are still measured in the note's characters.
    accented = "é"
    text = accented * 100 + "get" + accented * 100

    [hit] = search("get", [("notes/a.md", "Drills", text)])

    assert hit.snippets == ((accented * 30, "get", accented * 30),)


# ---------------------------------------------------------------- audit: names


def test_the_file_name_matches_even_when_the_title_does_not() -> None:
    [hit] = search("get", [("guides/phrasal-get.md", "Phrasal verbs", "Nothing here.")])

    assert (hit.path, hit.name_match, hit.snippets) == ("guides/phrasal-get.md", True, ())


def test_the_extension_is_not_part_of_the_name() -> None:
    assert search("md", [("notes/a.md", "A", "Nothing here."), ("b.md", "B", "Nor here.")]) == []


def test_a_name_match_also_shows_its_content() -> None:
    [hit] = search("get", [("notes/get.md", "Get up", "I get up at six.")])

    assert hit.name_match is True
    assert hit.snippets == (("I ", "get", " up at six."),)


def test_name_matches_come_first_even_past_the_cap() -> None:
    by_text = [(f"notes/n{i}.md", f"Note {i}", "I get up early.") for i in range(60)]
    by_name = ("notes/z.md", "Get together", "Nothing here.")

    results = search("get", [*by_text, by_name])

    assert len(results) == 50
    assert (results[0].path, results[0].name_match) == ("notes/z.md", True)
    assert all(not hit.name_match for hit in results[1:])


def test_a_note_without_text_or_title_is_skipped() -> None:
    assert search("get", [("notes/a.md", "", "")]) == []
