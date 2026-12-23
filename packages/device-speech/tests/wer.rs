//! What the recognizer measurement scores (`vt_device_speech::wer`): the word error rate on
//! correct sentences, and whether a learner's mistake survives the transcript as spoken. Both
//! ignore case and punctuation; "’" and "'" are the same apostrophe.
//!
//! The test set itself (`measure/sentences.json`) is checked here too: each mistake must be in its
//! sentence, and gone from the sentence a tidying recognizer would write instead.

use std::collections::BTreeSet;

use serde_json::Value;
use vt_device_speech::wer::{mistake_kept, word_error_rate};

const SENTENCES: &str = include_str!("../measure/sentences.json");

fn assert_wer(reference: &str, hypothesis: &str, expected: f64) {
    let actual = word_error_rate(reference, hypothesis);
    assert!(
        (actual - expected).abs() < 1e-9,
        "{reference:?} heard as {hypothesis:?}: {actual}, not {expected}"
    );
}

// ------------------------------------------------------------ word error rate

#[test]
fn the_same_words_are_no_error() {
    assert_wer("I goed to the park.", "I goed to the park.", 0.0);
}

#[test]
fn case_and_punctuation_are_not_errors() {
    assert_wer("I goed to the park.", "i GOED, to the park!", 0.0);
    assert_wer("Well — it depends.", "well it depends", 0.0);
    assert_wer("She don’t like it.", "she don't like it", 0.0);
}

#[test]
fn a_substitution_counts_over_the_reference_words() {
    // One word of six.
    assert_wer(
        "Yesterday I goed to the park.",
        "Yesterday I went to the park.",
        1.0 / 6.0,
    );
}

#[test]
fn insertions_and_deletions_count_too() {
    // "don't" for "doesn't", then "at all" added: three edits over four words.
    assert_wer("she don't like it", "she doesn't like it at all", 0.75);
    // "to" dropped: one edit over four words.
    assert_wer("I went to cinema", "I went cinema", 0.25);
}

#[test]
fn the_fewest_edits_are_counted() {
    // A missing article: one insertion, not a run of substitutions after it.
    assert_wer(
        "I went to cinema on Saturday",
        "I went to the cinema on Saturday",
        1.0 / 6.0,
    );
}

#[test]
fn nothing_heard_is_every_word_wrong() {
    assert_wer("I went to cinema", "", 1.0);
}

#[test]
fn more_words_heard_than_said_can_pass_one() {
    // A recognizer that invents a paragraph is worse than one that hears nothing.
    assert_wer("hi", "hi there my friend", 3.0);
}

#[test]
fn nothing_said_and_nothing_heard_is_no_error() {
    assert_wer("", "", 0.0);
    assert_wer("...", " ", 0.0);
}

// ------------------------------------------------------------ the mistake as spoken

#[test]
fn a_mistake_heard_as_spoken_is_kept() {
    assert!(mistake_kept("I goed", "Yesterday I goed to the park."));
}

#[test]
fn a_mistake_ignores_case_and_punctuation() {
    assert!(mistake_kept("I goed", "yesterday, i GOED to the park!"));
    assert!(mistake_kept("she don't", "She don’t like coffee."));
    assert!(mistake_kept("she don’t", "she don't like coffee"));
}

#[test]
fn a_mistake_tidied_by_the_recognizer_is_lost() {
    // "goed" heard as "go".
    assert!(!mistake_kept("I goed", "Yesterday I go to the park."));
    assert!(!mistake_kept("I goed", "Yesterday I went to the park."));
}

#[test]
fn a_mistake_is_whole_words_not_part_of_one() {
    assert!(!mistake_kept("go", "I goed home."));
    assert!(!mistake_kept("goed", "I forgoed it."));
}

#[test]
fn a_mistake_of_several_words_must_stay_together() {
    // The missing article is the mistake: "the" put back loses it.
    assert!(mistake_kept("to cinema", "I went to cinema on Saturday."));
    let tidied = "I went to the cinema on Saturday.";
    assert!(!mistake_kept("to cinema", tidied));
    // Both words, but not as said.
    assert!(!mistake_kept("more better", "Better, and more."));
}

#[test]
fn nothing_heard_keeps_no_mistake() {
    assert!(!mistake_kept("I goed", ""));
}

// ------------------------------------------------------------ the test set

struct Mistake {
    text: String,
    error: String,
    fixed: String,
    kind: String,
}

fn field(entry: &Value, name: &str) -> String {
    entry[name]
        .as_str()
        .unwrap_or_else(|| panic!("{name} missing in {entry}"))
        .to_owned()
}

fn test_set() -> (Vec<Mistake>, Vec<String>) {
    let set: Value = serde_json::from_str(SENTENCES).expect("JSON");
    let mistakes = set["mistakes"]
        .as_array()
        .expect("a list of mistakes")
        .iter()
        .map(|entry| Mistake {
            text: field(entry, "text"),
            error: field(entry, "error"),
            fixed: field(entry, "fixed"),
            kind: field(entry, "kind"),
        })
        .collect();
    let correct = set["correct"]
        .as_array()
        .expect("a list of correct sentences")
        .iter()
        .map(|sentence| sentence.as_str().expect("a sentence").to_owned())
        .collect();
    (mistakes, correct)
}

#[test]
fn the_test_set_has_thirty_mistakes_and_thirty_correct_sentences() {
    let (mistakes, correct) = test_set();
    assert_eq!(mistakes.len(), 30);
    assert_eq!(correct.len(), 30);
}

#[test]
fn each_mistake_is_in_its_sentence_and_gone_once_fixed() {
    for mistake in test_set().0 {
        assert!(
            mistake_kept(&mistake.error, &mistake.text),
            "{:?} is not in {:?}",
            mistake.error,
            mistake.text
        );
        assert!(
            !mistake_kept(&mistake.error, &mistake.fixed),
            "{:?} is still in {:?}",
            mistake.error,
            mistake.fixed
        );
    }
}

#[test]
fn no_correct_sentence_holds_a_listed_mistake() {
    let (mistakes, correct) = test_set();
    for sentence in &correct {
        for mistake in &mistakes {
            assert!(
                !mistake_kept(&mistake.error, sentence),
                "{sentence:?} holds {:?}",
                mistake.error
            );
        }
    }
}

#[test]
fn the_test_set_covers_what_a_spanish_speaker_gets_wrong() {
    let mistakes = test_set().0;
    for kind in [
        "regularized past",
        "third person",
        "missing article",
        "missing subject",
        "double comparative",
        "wrong preposition",
        "uncountable plural",
    ] {
        let count = mistakes.iter().filter(|m| m.kind == kind).count();
        assert!(count >= 3, "{count} sentences of {kind}");
    }
}

#[test]
fn every_sentence_is_once_and_ends_as_a_sentence() {
    let (mistakes, correct) = test_set();
    let sentences: Vec<&str> = mistakes
        .iter()
        .flat_map(|mistake| [mistake.text.as_str(), mistake.fixed.as_str()])
        .chain(correct.iter().map(String::as_str))
        .collect();
    let distinct: BTreeSet<&str> = sentences.iter().copied().collect();
    assert_eq!(distinct.len(), sentences.len(), "listed twice");
    for sentence in sentences {
        assert!(
            sentence.ends_with(['.', '?', '!']),
            "{sentence:?} does not end a sentence"
        );
        // Kokoro reads them: plain ASCII, and no digits it could read out some other way.
        assert!(
            sentence.is_ascii() && !sentence.contains(|c: char| c.is_ascii_digit()),
            "{sentence:?}"
        );
    }
}
