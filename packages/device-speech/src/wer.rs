//! What the measurement scores: the word error rate, and whether a learner's mistake reached the
//! transcript as it was said. Neither looks at case or punctuation.

/// The fewest words to change, add or drop to turn `reference` into `hypothesis`, over the words
/// of `reference`: 0 is perfect, and it can pass 1.
#[must_use]
pub fn word_error_rate(reference: &str, hypothesis: &str) -> f64 {
    let (reference, hypothesis) = (words(reference), words(hypothesis));
    #[allow(clippy::cast_precision_loss, reason = "a sentence's words")]
    let rate = edits(&reference, &hypothesis) as f64 / reference.len().max(1) as f64;
    rate
}

/// Whether the words of `error` are together, in order, in `transcript`.
#[must_use]
pub fn mistake_kept(error: &str, transcript: &str) -> bool {
    let (error, transcript) = (words(error), words(transcript));
    !error.is_empty() && transcript.windows(error.len()).any(|said| said == error)
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|word| {
            word.trim_matches(|character: char| !character.is_alphanumeric())
                .replace('’', "'")
                .to_lowercase()
        })
        .filter(|word| !word.is_empty())
        .collect()
}

/// The Levenshtein distance between two lists of words.
fn edits(from: &[String], to: &[String]) -> usize {
    let mut row: Vec<usize> = (0..=to.len()).collect();
    for (above, word) in from.iter().enumerate() {
        let mut diagonal = above;
        row[0] = above + 1;
        for (column, other) in to.iter().enumerate() {
            let changed = diagonal + usize::from(word != other);
            diagonal = row[column + 1];
            row[column + 1] = changed.min(diagonal + 1).min(row[column] + 1);
        }
    }
    row[to.len()]
}
