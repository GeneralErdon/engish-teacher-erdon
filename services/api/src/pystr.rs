//! Python's `str` character classes, by the Unicode 16 tables Python 3.14 uses
//! (`unicode-general-category` 1.1.0): Rust's `char` classes and the `regex` crate's `\w` and `\s`
//! are not Python's.

use unicode_general_category::GeneralCategory::{
    DecimalNumber, LetterNumber, LowercaseLetter, ModifierLetter, OtherLetter, OtherNumber,
    TitlecaseLetter, UppercaseLetter,
};
use unicode_general_category::get_general_category;

/// `str.isalnum()` for one character: a letter (L*), or a number (Nd, Nl, No).
#[must_use]
pub fn is_alnum(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric();
    }
    matches!(
        get_general_category(c),
        UppercaseLetter
            | LowercaseLetter
            | TitlecaseLetter
            | ModifierLetter
            | OtherLetter
            | DecimalNumber
            | LetterNumber
            | OtherNumber
    )
}

/// `re`'s `\w`: `str.isalnum()` or `_`.
#[must_use]
pub fn is_word(c: char) -> bool {
    c == '_' || is_alnum(c)
}

/// `str.isspace()` for one character: Unicode's white space, and the separators U+001C to
/// U+001F.
#[must_use]
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `str.split()`: the words between runs of white space.
#[must_use]
pub fn split_whitespace(text: &str) -> Vec<&str> {
    text.split(is_space)
        .filter(|word| !word.is_empty())
        .collect()
}

/// `str.strip()`.
#[must_use]
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}
