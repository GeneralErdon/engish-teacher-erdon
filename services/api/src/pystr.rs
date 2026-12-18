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

/// `str.splitlines(keepends)`: lines end at `\n`, `\r\n`, `\r`, `\x0b`, `\x0c`, `\x1c` to
/// `\x1e`, NEL, LS and PS; a final line break opens no empty line.
#[must_use]
pub fn splitlines(text: &str, keepends: bool) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let after = match c {
            '\r' => match chars.peek() {
                Some(&(next, '\n')) => {
                    chars.next();
                    next + 1
                }
                _ => at + 1,
            },
            '\n' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => at + c.len_utf8(),
            _ => continue,
        };
        lines.push(if keepends {
            &text[start..after]
        } else {
            &text[start..at]
        });
        start = after;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// `str.casefold()`: Unicode's default case folding.
#[must_use]
pub fn casefold(text: &str) -> String {
    caseless::default_case_fold_str(text)
}

/// NFKD, without the characters `unicodedata.combining` gives a class other than 0: accents
/// folded off, as `paths._slug` folds them.
#[must_use]
pub fn without_marks_nfkd(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    use unicode_normalization::char::canonical_combining_class;
    text.nfkd()
        .filter(|&c| canonical_combining_class(c) == 0)
        .collect()
}
