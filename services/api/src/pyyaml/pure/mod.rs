//! PyYAML 6.0.3's pure-Python loader, which `frontmatter._safe_load` reads a text with when
//! libyaml refuses it: the reader, the scanner, the tokens and the parser (`reader.py`,
//! `scanner.py`, `tokens.py`, `parser.py`), ported line for line, then the composer and
//! `SafeConstructor` libyaml's events go through too.

pub mod parser;
pub mod reader;
pub mod scanner;
pub mod token;

use self::parser::Parser;
use self::reader::Reader;
use self::scanner::Scanner;
use self::token::Token;
use super::compose::{Nesting, compose_with};
use super::construct::{CALLER_FRAMES, construct_after};
use super::event::Event;
use super::{Value, YamlError};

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

/// `list(yaml.parse(text, Loader=yaml.SafeLoader))`: every event, or the first error.
///
/// # Errors
/// The reader's, the scanner's or the parser's refusal, or an exception Python lets escape.
pub fn parse(text: &str) -> Result<Vec<Event>, YamlError> {
    Parser::new(Scanner::new(Reader::new(text)?)).collect()
}

/// `yaml.load(text, Loader=yaml.SafeLoader)`: `None` for an empty stream.
///
/// # Errors
/// A `YAMLError` (`ErrorKind::Yaml`), or an exception Python lets escape (`ErrorKind::Escape`).
pub fn load(text: &str) -> Result<Value, YamlError> {
    let mut parser = Parser::new(Scanner::new(Reader::new(text)?));
    match compose_with(&mut parser, Nesting::Pure)? {
        // `yaml.safe_load` calls `yaml.load`: one frame more than `CSafeLoader`'s path.
        Some(document) => construct_after(&document, CALLER_FRAMES + 1),
        None => Ok(Value::Null),
    }
}
