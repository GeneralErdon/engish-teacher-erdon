//! PyYAML's YAML 1.1 `Resolver`: the tag a plain scalar implies, chosen by its first character
//! and the regular expressions of `resolver.py` (`^` as `\A`, `$` as `\n?\z`: Python's `$` also
//! matches before a final line break).

use std::sync::LazyLock;

use regex::Regex;

use super::tags;

fn pattern(body: &str) -> Regex {
    Regex::new(&format!(r"\A(?:{body})\n?\z")).expect("a valid resolver pattern")
}

static BOOL: LazyLock<Regex> = LazyLock::new(|| {
    pattern("yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF")
});
static FLOAT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?",
        r"|\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?",
        r"|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*",
        r"|[-+]?\.(?:inf|Inf|INF)",
        r"|\.(?:nan|NaN|NAN)",
    ))
});
static INT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"[-+]?0b[0-1_]+",
        r"|[-+]?0[0-7_]+",
        r"|[-+]?(?:0|[1-9][0-9_]*)",
        r"|[-+]?0x[0-9a-fA-F_]+",
        r"|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+",
    ))
});
static MERGE: LazyLock<Regex> = LazyLock::new(|| pattern("<<"));
static NULL: LazyLock<Regex> = LazyLock::new(|| pattern("~|null|Null|NULL|"));
static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]",
        r"|[0-9][0-9][0-9][0-9]-[0-9][0-9]?-[0-9][0-9]?",
        r"(?:[Tt]|[ \t]+)[0-9][0-9]?",
        r":[0-9][0-9]:[0-9][0-9](?:\.[0-9]*)?",
        r"(?:[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?))?",
    ))
});
static VALUE: LazyLock<Regex> = LazyLock::new(|| pattern("="));
static YAML: LazyLock<Regex> = LazyLock::new(|| pattern(r"!|&|\*"));

/// The resolvers tried for a value starting with `first`, in the order `resolver.py` added them.
fn resolvers(first: Option<char>) -> Vec<(&'static str, &'static Regex)> {
    let entry = |tag: &'static str, regex: &'static LazyLock<Regex>| (tag, &**regex);
    match first {
        None | Some('~') => vec![entry(tags::NULL, &NULL)],
        Some('y' | 'Y' | 't' | 'T' | 'f' | 'F' | 'o' | 'O') => vec![entry(tags::BOOL, &BOOL)],
        Some('n' | 'N') => vec![entry(tags::BOOL, &BOOL), entry(tags::NULL, &NULL)],
        Some('-' | '+') => vec![entry(tags::FLOAT, &FLOAT), entry(tags::INT, &INT)],
        Some('0'..='9') => vec![
            entry(tags::FLOAT, &FLOAT),
            entry(tags::INT, &INT),
            entry(tags::TIMESTAMP, &TIMESTAMP),
        ],
        Some('.') => vec![entry(tags::FLOAT, &FLOAT)],
        Some('<') => vec![entry(tags::MERGE, &MERGE)],
        Some('=') => vec![entry(tags::VALUE, &VALUE)],
        Some('!' | '&' | '*') => vec![entry(tags::YAML, &YAML)],
        Some(_) => Vec::new(),
    }
}

/// The tag of a scalar: implied by its value when the plain style leaves the tag out
/// (`implicit.0`), else `str`.
#[must_use]
pub fn resolve_scalar(value: &str, implicit: (bool, bool)) -> &'static str {
    if implicit.0 {
        for (tag, regex) in resolvers(value.chars().next()) {
            if regex.is_match(value) {
                return tag;
            }
        }
    }
    tags::STR
}
