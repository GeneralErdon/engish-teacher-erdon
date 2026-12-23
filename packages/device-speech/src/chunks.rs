//! Cutting a reply into what Kokoro says at once. It gives no audio until it has a whole chunk, so
//! a short first one lets the tutor start talking sooner.

use crate::phonemes::phoneme_ids;

/// Kokoro's context, 512 tokens, less the pad at each end.
pub const MAX_TOKENS: usize = 510;

/// Characters a first chunk needs: a shorter one sounds clipped, and buys little time.
const FIRST_CHUNK_CHARS: usize = 12;

const CLAUSE_ENDS: [char; 7] = [',', ';', ':', '—', '.', '!', '?'];
const SENTENCE_ENDS: [char; 3] = ['.', '!', '?'];

/// `text` in chunks, each without the spaces around it: the first ends with a clause, the others
/// with a sentence. A mark ends one only before a space, so "1,000" and "3:30" stay whole.
#[must_use]
pub fn chunks(text: &str) -> Vec<&str> {
    let text = text.trim();
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut characters = text.char_indices().peekable();
    while let Some((at, mark)) = characters.next() {
        if !characters
            .peek()
            .is_some_and(|(_, next)| next.is_whitespace())
        {
            continue;
        }
        let end = at + mark.len_utf8();
        let ends = if chunks.is_empty() {
            CLAUSE_ENDS.contains(&mark) && text[..end].chars().count() >= FIRST_CHUNK_CHARS
        } else {
            SENTENCE_ENDS.contains(&mark)
        };
        if ends {
            chunks.push(text[start..end].trim_start());
            start = end;
        }
    }
    let rest = text[start..].trim_start();
    if !rest.is_empty() {
        chunks.push(rest);
    }
    chunks
}

/// `phonemes` in parts Kokoro's context holds: cut between words, or inside a word that is too
/// long on its own.
#[must_use]
pub fn within_limit(phonemes: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    // The part being filled: its bytes and its tokens.
    let mut part = 0..0;
    let mut size = 0;
    for word in phonemes.split_whitespace() {
        let start = word.as_ptr() as usize - phonemes.as_ptr() as usize;
        let tokens = phoneme_ids(word).len();
        let gap = phoneme_ids(&phonemes[part.end..start]).len();
        if !part.is_empty() && size + gap + tokens <= MAX_TOKENS {
            part.end = start + word.len();
            size += gap + tokens;
            continue;
        }
        if !part.is_empty() {
            parts.push(&phonemes[part]);
        }
        part = start..start;
        size = 0;
        for symbol in word.chars() {
            let token = phoneme_ids(symbol.encode_utf8(&mut [0; 4])).len();
            if size + token > MAX_TOKENS {
                parts.push(&phonemes[part.clone()]);
                part = part.end..part.end;
                size = 0;
            }
            part.end += symbol.len_utf8();
            size += token;
        }
    }
    if !part.is_empty() {
        parts.push(&phonemes[part]);
    }
    parts
}
