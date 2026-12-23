//! The recognizers' token ids back to text (`vt_device_speech::tokens::Detokenizer`), from each
//! model's own `tokenizer.json`. The two candidates use the two formats Hugging Face writes:
//!
//! - Whisper: byte-level BPE (GPT-2's), where every byte is a printable stand-in character, `Ġ` a
//!   space and `âĢĻ` the three bytes of "’".
//! - Moonshine: `SentencePiece` pieces, where "▁" starts a word and a character the vocabulary
//!   lacks comes as byte tokens (`<0xE2>`), Llama's byte fallback.
//!
//! The fixtures below keep the real files' shape (`added_tokens`, `decoder`, `model.vocab`) with a
//! handful of tokens. Special tokens (start, language, task, end) are never text. The text comes
//! back without the space a first word carries.

use vt_device_speech::tokens::Detokenizer;

/// Whisper's `tokenizer.json`, cut down: the special tokens around a transcript, and the pieces of
/// "I goed to the park." and "She don’t like it, café."
const WHISPER: &str = r#"{
  "version": "1.0",
  "truncation": null,
  "padding": null,
  "added_tokens": [
    {"id": 100, "content": "<|endoftext|>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
    {"id": 101, "content": "<|startoftranscript|>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
    {"id": 102, "content": "<|en|>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
    {"id": 103, "content": "<|transcribe|>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
    {"id": 104, "content": "<|notimestamps|>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true}
  ],
  "normalizer": null,
  "pre_tokenizer": {"type": "ByteLevel", "add_prefix_space": false, "trim_offsets": true, "use_regex": true},
  "post_processor": null,
  "decoder": {"type": "ByteLevel", "add_prefix_space": true, "trim_offsets": true, "use_regex": true},
  "model": {
    "type": "BPE",
    "dropout": null,
    "unk_token": null,
    "continuing_subword_prefix": "",
    "end_of_word_suffix": "",
    "fuse_unk": false,
    "byte_fallback": false,
    "vocab": {
      ".": 0, ",": 1, "t": 2, "ed": 3,
      "ĠI": 10, "Ġgo": 11, "Ġto": 12, "Ġthe": 13, "Ġpark": 14,
      "ĠShe": 15, "Ġdon": 16, "âĢĻ": 17, "Ġlike": 18, "Ġit": 19, "Ġcaf": 20, "Ã©": 21,
      "Ċ": 22, "<|endoftext|>": 100, "<|startoftranscript|>": 101, "<|en|>": 102,
      "<|transcribe|>": 103, "<|notimestamps|>": 104
    },
    "merges": ["Ġ t", "Ġ g", "e d"]
  }
}"#;

/// Moonshine's `tokenizer.json`, cut down: `SentencePiece` pieces with byte fallback.
const MOONSHINE: &str = r#"{
  "version": "1.0",
  "truncation": null,
  "padding": null,
  "added_tokens": [
    {"id": 0, "content": "<unk>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
    {"id": 1, "content": "<s>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
    {"id": 2, "content": "</s>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true}
  ],
  "normalizer": {"type": "Sequence", "normalizers": [
    {"type": "Prepend", "prepend": "▁"},
    {"type": "Replace", "pattern": {"String": " "}, "content": "▁"}
  ]},
  "pre_tokenizer": null,
  "post_processor": null,
  "decoder": {"type": "Sequence", "decoders": [
    {"type": "Replace", "pattern": {"String": "▁"}, "content": " "},
    {"type": "ByteFallback"},
    {"type": "Fuse"},
    {"type": "Strip", "content": " ", "start": 1, "stop": 0}
  ]},
  "model": {
    "type": "BPE",
    "dropout": null,
    "unk_token": "<unk>",
    "continuing_subword_prefix": null,
    "end_of_word_suffix": null,
    "fuse_unk": true,
    "byte_fallback": true,
    "vocab": {
      "<unk>": 0, "<s>": 1, "</s>": 2,
      "<0x0A>": 3, "<0xC3>": 4, "<0xA9>": 5, "<0xE2>": 6, "<0x80>": 7, "<0x99>": 8,
      "▁I": 10, "▁go": 11, "ed": 12, "▁to": 13, "▁the": 14, "▁park": 15, ".": 16,
      "▁She": 17, "▁don": 18, "t": 19, "▁like": 20, "▁it": 21, ",": 22, "▁caf": 23
    },
    "merges": [["▁", "t"], ["e", "d"]]
  }
}"#;

fn whisper() -> Detokenizer {
    let parsed = Detokenizer::from_json(WHISPER.as_bytes());
    parsed.expect("Whisper's format")
}

fn moonshine() -> Detokenizer {
    let parsed = Detokenizer::from_json(MOONSHINE.as_bytes());
    parsed.expect("Moonshine's format")
}

#[test]
fn whisper_a_transcript_between_its_special_tokens() {
    // <|startoftranscript|><|en|><|transcribe|><|notimestamps|> I goed to the park. <|endoftext|>
    let ids = [101, 102, 103, 104, 10, 11, 3, 12, 13, 14, 0, 100];
    assert_eq!(whisper().decode(&ids), "I goed to the park.");
}

#[test]
fn whisper_bytes_come_back_as_utf8() {
    // "’" is three bytes (âĢĻ), "é" two (Ã©).
    let ids = [15, 16, 17, 2, 18, 19, 1, 20, 21, 0];
    assert_eq!(whisper().decode(&ids), "She don’t like it, café.");
}

#[test]
fn whisper_a_newline_inside_is_kept_and_the_ends_are_trimmed() {
    // Ċ is the newline byte; "ĠShe" brings its own space after it.
    let ids = [22, 10, 11, 3, 0, 22, 15, 16, 17, 2, 18, 19, 0, 22];
    assert_eq!(whisper().decode(&ids), "I goed.\n She don’t like it.");
}

#[test]
fn moonshine_a_transcript_between_its_special_tokens() {
    // <s> I goed to the park. </s>
    let ids = [1, 10, 11, 12, 13, 14, 15, 16, 2];
    assert_eq!(moonshine().decode(&ids), "I goed to the park.");
}

#[test]
fn moonshine_byte_tokens_join_into_one_character() {
    // "’" as <0xE2><0x80><0x99>, "é" as <0xC3><0xA9>.
    let ids = [1, 17, 18, 6, 7, 8, 19, 20, 21, 22, 23, 4, 5, 16, 2];
    assert_eq!(moonshine().decode(&ids), "She don’t like it, café.");
}

#[test]
fn moonshine_a_newline_byte_is_a_newline() {
    // "▁She" brings its own space after it.
    let ids = [1, 10, 11, 12, 16, 3, 17, 18, 6, 7, 8, 19, 20, 21, 16, 2];
    assert_eq!(moonshine().decode(&ids), "I goed.\n She don’t like it.");
}

#[test]
fn moonshine_unknown_is_not_text() {
    let ids = [1, 10, 0, 11, 12, 16, 2];
    assert_eq!(moonshine().decode(&ids), "I goed.");
}

#[test]
fn ids_outside_the_vocabulary_are_skipped_not_a_panic() {
    assert_eq!(whisper().decode(&[10, 11, 3, 99_999, 0]), "I goed.");
    assert_eq!(moonshine().decode(&[10, 11, 12, u32::MAX, 16]), "I goed.");
}

#[test]
fn a_byte_sequence_cut_short_is_not_a_panic() {
    // The first byte of "’" alone, then a word: not valid UTF-8 on its own.
    let text = moonshine().decode(&[1, 18, 6, 20, 2]);
    assert!(text.starts_with("don"), "{text:?}");
    assert!(text.ends_with(" like"), "{text:?}");
    assert!(!text.contains("<0x"), "{text:?}");
}

#[test]
fn nothing_decoded_is_empty_text() {
    assert_eq!(whisper().decode(&[]), "");
    assert_eq!(whisper().decode(&[101, 102, 103, 104, 100]), "");
    assert_eq!(moonshine().decode(&[1, 2]), "");
}

#[test]
fn a_file_that_is_not_a_tokenizer_is_an_error() {
    assert!(Detokenizer::from_json(b"").is_err());
    assert!(Detokenizer::from_json(b"not json").is_err());
    assert!(Detokenizer::from_json(br#"{"version": "1.0"}"#).is_err());
}
