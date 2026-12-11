//! `frontmatter._safe_load`: YAML read through libyaml, and read again by pure PyYAML when
//! libyaml refuses it.

use super::compose::TOO_DEEP;
use super::{ErrorKind, Value, YamlError, libyaml, pure};

/// `_safe_load(text)`: `yaml.load` with `CSafeLoader`; on a `YAMLError`, `yaml.safe_load`,
/// whose value or error is the answer. An exception Python lets escape is the answer at once,
/// and so is a nesting deeper than the composer reads (ruling: no further fallback).
///
/// # Errors
/// The refusal, as [`libyaml::load`] or [`pure::load`] gives it.
pub fn safe_load(text: &str) -> Result<Value, YamlError> {
    match libyaml::load(text) {
        Err(error)
            if error.kind == ErrorKind::Yaml && error.problem.as_deref() != Some(TOO_DEEP) =>
        {
            pure::load(text)
        }
        result => result,
    }
}
