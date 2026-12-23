//! How a reply is cut before Kokoro speaks it (`vt_device_speech::chunks`).
//!
//! `chunks` cuts the text only after `, ; : — . ! ?` followed by a space, so "1,000" and "3:30"
//! stay whole. The first chunk ends at the first such cut at or after 12 characters, so the first
//! audio comes sooner; later chunks end at sentence ends. Chunks are slices of the text without
//! the spaces around them, and nothing else is lost.
//!
//! `within_limit` then cuts a chunk's phonemes into parts of at most 510 Kokoro tokens (as
//! `phoneme_ids` counts them): between words, or inside a word that alone is longer (a URL read
//! out).

use vt_device_speech::chunks::{chunks, within_limit};
use vt_device_speech::phonemes::phoneme_ids;

/// Kokoro's context, 512, less its two pads.
const LIMIT: usize = 510;

/// A misaki word of five Kokoro tokens.
const WORD: &str = "wˈɜɹd";

/// Every character of `text` but whitespace, in order: what a cut must not lose.
fn letters(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn tokens(part: &str) -> usize {
    phoneme_ids(part).len()
}

/// The cuts lose nothing and leave no stray spaces.
fn assert_whole(text: &str, parts: &[&str]) {
    assert_eq!(letters(&parts.concat()), letters(text), "{parts:?}");
    for part in parts {
        assert!(!part.is_empty(), "an empty part in {parts:?}");
        assert_eq!(part.trim(), *part, "spaces around {part:?}");
    }
}

// ------------------------------------------------------------ chunks

#[test]
fn the_first_chunk_ends_at_the_first_cut_from_twelve_characters_on() {
    let text = "Hi, Ana. I think you are right, and I agree. See you soon!";
    let parts = chunks(text);
    // "Hi," and "Hi, Ana." are too short to start with.
    let expected = [
        "Hi, Ana. I think you are right,",
        "and I agree.",
        "See you soon!",
    ];
    assert_eq!(parts, expected);
    assert_whole(text, &parts);
}

#[test]
fn twelve_characters_are_enough_and_eleven_are_not() {
    // "Hello there," is twelve.
    assert_eq!(
        chunks("Hello there, Ana. Bye."),
        ["Hello there,", "Ana.", "Bye."]
    );
    // "Well, okay," is eleven.
    assert_eq!(
        chunks("Well, okay, fine then. Bye."),
        ["Well, okay, fine then.", "Bye."]
    );
}

#[test]
fn twelve_characters_not_twelve_bytes() {
    // "ah — oh —" is nine characters but thirteen bytes.
    assert_eq!(chunks("ah — oh — no, then."), ["ah — oh — no,", "then."]);
}

#[test]
fn the_first_chunk_may_end_at_any_of_the_marks() {
    for mark in [",", ";", ":", "—", ".", "!", "?"] {
        let text = format!("We met last week{mark} it was fine.");
        assert_eq!(
            chunks(&text),
            [format!("We met last week{mark}").as_str(), "it was fine."],
            "{mark}"
        );
    }
}

#[test]
fn later_chunks_end_only_at_sentence_ends() {
    let text = "Good morning, Ana. How are you today, my friend? I am fine, thanks; and you: well?";
    let parts = chunks(text);
    let expected = [
        "Good morning,",
        "Ana.",
        "How are you today, my friend?",
        "I am fine, thanks; and you: well?",
    ];
    assert_eq!(parts, expected);
    assert_whole(text, &parts);
}

#[test]
fn every_sentence_end_cuts_a_later_chunk() {
    assert_eq!(
        chunks("That is a good question. Really! Why? Because."),
        ["That is a good question.", "Really!", "Why?", "Because."]
    );
}

#[test]
fn never_inside_a_number_or_a_time() {
    let text = "We need 1,000 dollars by 3:30 tomorrow, please. It costs 2.50, or 1,250.75 in all.";
    let parts = chunks(text);
    let expected = [
        "We need 1,000 dollars by 3:30 tomorrow,",
        "please.",
        "It costs 2.50, or 1,250.75 in all.",
    ];
    assert_eq!(parts, expected);
    assert_whole(text, &parts);
}

#[test]
fn a_mark_without_a_space_after_it_does_not_cut() {
    // A closing quote or a bracket after the mark: no space, no cut.
    let text = "She said \"you are right.\" Then she left (quickly.) The end.";
    assert_eq!(chunks(text), [text]);
}

#[test]
fn text_without_any_mark_is_one_chunk() {
    assert_eq!(
        chunks("hello there my good friend"),
        ["hello there my good friend"]
    );
}

#[test]
fn a_tail_without_a_mark_is_the_last_chunk() {
    assert_eq!(
        chunks("Good morning, Ana. See you"),
        ["Good morning,", "Ana.", "See you"]
    );
}

#[test]
fn a_short_reply_is_one_chunk() {
    assert_eq!(chunks("Yes."), ["Yes."]);
    assert_eq!(chunks("Oh, yes!"), ["Oh, yes!"]);
}

#[test]
fn spaces_around_and_between_are_not_text() {
    let text = "  Good morning,   Ana.  Bye.  ";
    let parts = chunks(text);
    assert_eq!(parts, ["Good morning,", "Ana.", "Bye."]);
    assert_whole(text, &parts);
}

#[test]
fn nothing_to_say_is_no_chunk() {
    for text in ["", "   "] {
        let parts = chunks(text);
        assert!(parts.is_empty(), "{parts:?}");
    }
}

#[test]
fn a_long_reply_loses_nothing() {
    let text = "Well, that is a really interesting point, and I think you are right about it. \
                However, there is one thing: the weather. It changes fast; sometimes too fast! \
                Do you agree? I hope so — because 3:30 is late, and 1,000 people will be there.";
    let parts = chunks(text);
    assert!(parts.len() > 3, "{parts:?}");
    assert_eq!(parts.join(" "), text);
    assert_whole(text, &parts);
}

// ------------------------------------------------------------ within_limit

#[test]
fn phonemes_within_the_limit_are_one_part() {
    assert_eq!(within_limit("həlˈO wˈɜɹld."), ["həlˈO wˈɜɹld."]);
}

#[test]
fn exactly_the_limit_is_one_part() {
    // 85 words of five tokens, 84 spaces and a full stop: 510.
    let phonemes = format!("{}.", [WORD; 85].join(" "));
    assert_eq!(tokens(&phonemes), LIMIT);
    assert_eq!(within_limit(&phonemes), [phonemes.as_str()]);
}

#[test]
fn one_token_over_starts_a_part_at_the_last_word() {
    let phonemes = format!("{} ə", [WORD; 85].join(" "));
    assert_eq!(tokens(&phonemes), LIMIT + 1);
    let first = [WORD; 85].join(" ");
    assert_eq!(within_limit(&phonemes), [first.as_str(), "ə"]);
}

#[test]
fn long_phonemes_are_cut_between_words_as_full_as_they_fit() {
    let phonemes = [WORD; 200].join(" ");
    let parts = within_limit(&phonemes);

    // 85 words fit in 509 tokens; 86 would take 515.
    let words: Vec<usize> = parts.iter().map(|part| part.split(' ').count()).collect();
    assert_eq!(words, [85, 85, 30]);
    for part in &parts {
        assert!(tokens(part) <= LIMIT, "{} tokens", tokens(part));
        assert!(
            part.split(' ').all(|word| word == WORD),
            "a word was cut: {part:?}"
        );
    }
    assert_eq!(parts.join(" "), phonemes);
}

#[test]
fn a_word_longer_than_the_limit_is_cut_inside() {
    // A URL read out letter by letter can be one long word.
    let word = "ɛ".repeat(1200);
    let parts = within_limit(&word);
    let sizes: Vec<usize> = parts.iter().copied().map(tokens).collect();
    assert_eq!(sizes, [510, 510, 180]);
    assert_eq!(parts.concat(), word);
}

#[test]
fn a_long_word_among_short_ones_leaves_the_short_ones_whole() {
    let long = "ɛ".repeat(600);
    let phonemes = format!("hˈI {long} bˈI ðɛɹ.");
    let parts = within_limit(&phonemes);
    for part in &parts {
        assert!(tokens(part) <= LIMIT, "{} tokens", tokens(part));
    }
    assert_whole(&phonemes, &parts);
    let words: Vec<&str> = parts.iter().flat_map(|part| part.split(' ')).collect();
    assert!(words.contains(&"hˈI"), "{words:?}");
    assert!(words.contains(&"bˈI"), "{words:?}");
    assert!(words.contains(&"ðɛɹ."), "{words:?}");
}

#[test]
fn no_phonemes_is_no_part() {
    for phonemes in ["", "  "] {
        let parts = within_limit(phonemes);
        assert!(parts.is_empty(), "{parts:?}");
    }
}
