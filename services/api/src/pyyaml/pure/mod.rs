//! PyYAML 6.0.3's pure-Python loader, which `frontmatter._safe_load` reads a text with when
//! libyaml refuses it: the reader, the scanner and the tokens (`reader.py`, `scanner.py`,
//! `tokens.py`), ported line for line.

pub mod reader;
pub mod scanner;
pub mod token;

use self::reader::Reader;
use self::scanner::Scanner;
use self::token::Token;
use super::YamlError;

/// `list(yaml.scan(text, Loader=yaml.SafeLoader))`: every token, or the first error.
///
/// # Errors
/// The reader's or the scanner's refusal, or an exception Python lets escape.
pub fn scan(text: &str) -> Result<Vec<Token>, YamlError> {
    let mut scanner = Scanner::new(Reader::new(text)?);
    let mut tokens = Vec::new();
    while scanner.check_token(&[])? {
        if let Some(token) = scanner.get_token()? {
            tokens.push(token);
        }
    }
    Ok(tokens)
}
