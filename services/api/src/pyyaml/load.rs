//! `frontmatter._safe_load`: YAML read through libyaml, and read again by pure PyYAML when
//! libyaml refuses it.

use super::compose::TOO_DEEP;
use super::construct::TOO_LARGE;
use super::{ErrorKind, Value, YamlError, libyaml, pure};

/// `_safe_load(text)`: `yaml.load` with `CSafeLoader`; on a `YAMLError`, `yaml.safe_load`,
/// whose value or error is the answer. An exception Python lets escape is the answer at once,
/// and so are a nesting deeper than the composer reads and a document past `MAX_TEXT` (rulings:
/// no further fallback).
///
/// # Errors
/// The refusal, as [`libyaml::load`] or [`pure::load`] gives it.
pub fn safe_load(text: &str) -> Result<Value, YamlError> {
    match libyaml::load(text) {
        Err(error)
            if error.kind == ErrorKind::Yaml
                && !matches!(error.problem.as_deref(), Some(TOO_DEEP | TOO_LARGE)) =>
        {
            pure::load(text)
        }
        result => result,
    }
}
