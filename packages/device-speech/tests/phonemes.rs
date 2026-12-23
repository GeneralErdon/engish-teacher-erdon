//! Kokoro's input: misaki phonemes as token ids (`vt_device_speech::phonemes`).
//!
//! The ids are Kokoro's own vocabulary (`config.json`'s `vocab` in `hexgrad/Kokoro-82M`, the same
//! table the ONNX export reads). The pad id 0 that the model wants at both ends is the engine's
//! business, not this function's: what comes back is one id per phoneme Kokoro knows, so its
//! length is what the 510-token limit counts.

use vt_device_speech::phonemes::{has_sound, phoneme_ids};

#[test]
fn a_known_phoneme_string_gives_kokoros_ids() {
    // loqui-g2p's own example: "Hello world." in American English.
    assert_eq!(
        phoneme_ids("həlˈO wˈɜɹld."),
        [50, 83, 54, 156, 31, 16, 65, 156, 87, 123, 54, 46, 4]
    );
}

#[test]
fn british_vowels_and_the_length_mark_have_their_own_ids() {
    // "the water" as a British voice says it.
    assert_eq!(
        phoneme_ids("ðə wˈɔːtə"),
        [81, 83, 16, 65, 156, 76, 158, 62, 83]
    );
}

#[test]
fn kokoros_capital_diphthongs_are_single_tokens() {
    // eɪ, aɪ, oʊ, aʊ and ɔɪ are one symbol each in misaki: A, I, O, W, Y.
    assert_eq!(phoneme_ids("AIOWY"), [24, 25, 31, 39, 41]);
}

#[test]
fn prosody_punctuation_is_kept() {
    assert_eq!(phoneme_ids(";:,.!?"), [1, 2, 3, 4, 5, 6]);
}

#[test]
fn symbols_kokoro_does_not_know_are_dropped() {
    // misaki writes ❓ for a word it could not read; an emoji can reach here too.
    assert_eq!(phoneme_ids("h❓ə😀l"), [50, 83, 54]);
}

#[test]
fn nothing_to_say_is_no_ids() {
    for phonemes in ["", "❓😀🎉"] {
        let ids = phoneme_ids(phonemes);
        assert!(ids.is_empty(), "{phonemes:?}: {ids:?}");
    }
}

#[test]
fn one_id_per_known_symbol_however_long_the_text() {
    let word = "wˈɜɹd";
    let text = [word; 200].join(" ");
    // Five symbols a word, and a space between words.
    assert_eq!(phoneme_ids(&text).len(), 200 * 5 + 199);
}

#[test]
fn phonemes_with_a_sound_to_make() {
    for phonemes in ["həlˈO wˈɜɹld.", "ə", "A", "ˈɑː!", "… wˈɛl"] {
        assert!(has_sound(phonemes), "{phonemes:?}");
    }
}

#[test]
fn punctuation_alone_has_no_sound() {
    // Kokoro turns a lone "..." into noise.
    for phonemes in ["", " ", "...", "…", "—", ";:,.!?", "“ ” ( )", "❓", "😀🎉"] {
        assert!(!has_sound(phonemes), "{phonemes:?}");
    }
}

#[test]
fn letters_kokoro_does_not_know_have_no_sound() {
    // misaki writes "ɡ", never the "g" of the alphabet; Kokoro has no id for it.
    assert!(!has_sound("g"));
    assert!(!has_sound("ж"));
}
