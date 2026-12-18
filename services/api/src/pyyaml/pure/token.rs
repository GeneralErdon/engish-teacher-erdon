//! PyYAML 6.0.3's tokens (`tokens.py`).

use super::super::event::Mark;

/// A token and where it starts and ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: Mark,
    pub end: Mark,
}

/// A directive's value: `%YAML`'s version (each number as `str(int(digits))`), `%TAG`'s handle
/// and prefix, or nothing for any other directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectiveValue {
    None,
    Version(String, String),
    Tag { handle: String, prefix: String },
}

/// The kinds of `tokens.py`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    Directive {
        name: String,
        value: DirectiveValue,
    },
    DocumentStart,
    DocumentEnd,
    StreamStart,
    StreamEnd,
    BlockSequenceStart,
    BlockMappingStart,
    BlockEnd,
    FlowSequenceStart,
    FlowMappingStart,
    FlowSequenceEnd,
    FlowMappingEnd,
    Key,
    Value,
    BlockEntry,
    FlowEntry,
    Alias(String),
    Anchor(String),
    /// `!<uri>` and a lone `!` have no handle.
    Tag {
        handle: Option<String>,
        suffix: String,
    },
    /// `style`: `None` for plain, else `'`, `"`, `|` or `>`.
    Scalar {
        value: String,
        plain: bool,
        style: Option<char>,
    },
}

impl TokenKind {
    /// The token class's `id`, which the parser prints with `%r`.
    #[must_use]
    pub fn id(&self) -> &'static str {
        match self {
            Self::Directive { .. } => "<directive>",
            Self::DocumentStart => "<document start>",
            Self::DocumentEnd => "<document end>",
            Self::StreamStart => "<stream start>",
            Self::StreamEnd => "<stream end>",
            Self::BlockSequenceStart => "<block sequence start>",
            Self::BlockMappingStart => "<block mapping start>",
            Self::BlockEnd => "<block end>",
            Self::FlowSequenceStart => "[",
            Self::FlowMappingStart => "{",
            Self::FlowSequenceEnd => "]",
            Self::FlowMappingEnd => "}",
            Self::Key => "?",
            Self::Value => ":",
            Self::BlockEntry => "-",
            Self::FlowEntry => ",",
            Self::Alias(_) => "<alias>",
            Self::Anchor(_) => "<anchor>",
            Self::Tag { .. } => "<tag>",
            Self::Scalar { .. } => "<scalar>",
        }
    }
}
