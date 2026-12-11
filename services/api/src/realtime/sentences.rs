//! Cut a streamed reply into sentences, so each is spoken while the rest is still generated:
//! the tutor starts talking once its first sentence is complete, not after the whole reply.

use std::sync::LazyLock;

use regex::Regex;
use unicode_general_category::GeneralCategory::OtherSymbol;
use unicode_general_category::get_general_category;

use crate::pystr::{is_alnum, is_space, split_whitespace, strip};

/// Terminal punctuation (plus closing quotes, brackets or Markdown emphasis) followed by white
/// space, or a line break. Requiring the white space keeps "3.5" whole until more text arrives.
/// Python's `\s` holds U+001C to U+001F, which the `regex` crate's does not.
static END: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[.!?…]+["')\]*_]*[\s\x1C-\x1F]+|\n+"#).expect("a valid pattern")
});

/// Words whose full stop does not end the sentence.
const ABBREVIATIONS: [&str; 8] = ["mr.", "mrs.", "ms.", "dr.", "st.", "vs.", "e.g.", "i.e."];

/// Markdown's emphasis, headings, code and strike-through.
const MARKUP: [char; 5] = ['*', '_', '#', '`', '~'];

#[derive(Debug, Default)]
pub struct SentenceSplitter {
    pending: String,
}

impl SentenceSplitter {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add streamed text; return the sentences it completed.
    pub fn feed(&mut self, text: &str) -> Vec<String> {
        self.pending.push_str(text);
        let mut sentences = Vec::new();
        let mut start = 0;
        for found in END.find_iter(&self.pending) {
            let sentence = strip(&self.pending[start..found.end()]);
            // `sentence.split()[-1]`, found from the end: the sentence grows while it keeps
            // ending in abbreviations.
            let abbreviated = sentence
                .rsplit(is_space)
                .find(|word| !word.is_empty())
                .is_some_and(|word| ABBREVIATIONS.contains(&word.to_lowercase().as_str()));
            if sentence.is_empty() || abbreviated {
                continue;
            }
            sentences.push(sentence.to_owned());
            start = found.end();
        }
        self.pending.drain(..start);
        sentences
    }

    /// What is left once the reply is complete.
    pub fn flush(&mut self) -> Vec<String> {
        let rest = strip(&self.pending).to_owned();
        self.pending.clear();
        if rest.is_empty() {
            Vec::new()
        } else {
            vec![rest]
        }
    }
}

/// `sentence` without Markdown or symbols such as emoji (category So), or `None` when nothing is
/// left to say ("...").
#[must_use]
pub fn speakable(sentence: &str) -> Option<String> {
    let words: String = sentence
        .chars()
        .filter(|&c| get_general_category(c) != OtherSymbol && !MARKUP.contains(&c))
        .collect();
    let text = split_whitespace(&words).join(" ");
    text.chars().any(is_alnum).then_some(text)
}
