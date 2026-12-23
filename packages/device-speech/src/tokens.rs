//! A recognizer's tokens back to text, from the model's own `tokenizer.json`.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;

use crate::EngineError;

/// The parts of a Hugging Face `tokenizer.json` that turn ids into text.
#[derive(Deserialize)]
struct TokenizerFile {
    #[serde(default)]
    added_tokens: Vec<AddedToken>,
    decoder: Decoder,
    model: Vocabulary,
}

#[derive(Deserialize)]
struct AddedToken {
    id: u32,
    special: bool,
}

#[derive(Deserialize)]
struct Decoder {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Vocabulary {
    vocab: HashMap<String, u32>,
}

/// The bytes each token stands for. Special tokens (start, language, end) stand for none.
#[derive(Debug)]
pub struct Detokenizer {
    bytes: HashMap<u32, Box<[u8]>>,
}

impl Detokenizer {
    /// Reads `tokenizer.json`: Whisper's, whose vocabulary writes each byte as a printable
    /// character, or Moonshine's, whose pieces mark a space as "▁" and a lone byte as "<0xE2>".
    ///
    /// # Errors
    /// It is not such a file.
    pub fn from_json(json: &[u8]) -> Result<Self, EngineError> {
        let file: TokenizerFile = serde_json::from_slice(json)
            .map_err(|error| EngineError::Model(format!("tokenizer.json: {error}")))?;
        let special: HashSet<u32> = file
            .added_tokens
            .iter()
            .filter(|token| token.special)
            .map(|token| token.id)
            .collect();
        let byte_level = (file.decoder.kind == "ByteLevel").then(byte_characters);
        let bytes = file
            .model
            .vocab
            .into_iter()
            .filter(|(_, id)| !special.contains(id))
            .map(|(token, id)| {
                let bytes = match &byte_level {
                    Some(characters) => token
                        .chars()
                        .filter_map(|character| characters.get(&character).copied())
                        .collect(),
                    None => piece_bytes(&token),
                };
                (id, bytes)
            })
            .collect();
        Ok(Self { bytes })
    }

    /// The text of `ids`, without the space a first word carries.
    #[must_use]
    pub fn decode(&self, ids: &[u32]) -> String {
        let bytes: Vec<u8> = ids
            .iter()
            .filter_map(|id| self.bytes.get(id))
            .flat_map(|token| token.iter().copied())
            .collect();
        String::from_utf8_lossy(&bytes).trim().to_owned()
    }
}

/// The byte each character of a byte-level vocabulary stands for (GPT-2's table): a printable
/// byte is its own Latin-1 character, and the others take the characters from U+0100 on, in order.
fn byte_characters() -> HashMap<char, u8> {
    let mut others = 0x100_u32..;
    (0..=u8::MAX)
        .filter_map(|byte| {
            let character = match byte {
                b'!'..=b'~' | 0xA1..=0xAC | 0xAE..=0xFF => Some(char::from(byte)),
                _ => others.next().and_then(char::from_u32),
            };
            Some((character?, byte))
        })
        .collect()
}

fn piece_bytes(piece: &str) -> Box<[u8]> {
    let byte = piece
        .strip_prefix("<0x")
        .and_then(|rest| rest.strip_suffix('>'))
        .and_then(|digits| u8::from_str_radix(digits, 16).ok());
    match byte {
        Some(byte) => Box::new([byte]),
        None => piece.replace('▁', " ").into_bytes().into_boxed_slice(),
    }
}
