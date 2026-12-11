//! Documents `PyYAML`'s `SafeConstructor` reads by recursion, through
//! `vt_api::pyyaml::libyaml::load`.
//!
//! - `flatten_mapping` calls itself for each merged mapping not yet flattened, and
//!   `construct_scalar` for each `=` key it follows. A chain of aliases, each merging the one
//!   before (or holding it under `=`), recurses once per link. Past Python's recursion limit
//!   (1000 frames, less its caller's), `RecursionError` ("maximum recursion depth exceeded")
//!   escapes `_load`, like the golden's other escapes: here an `ErrorKind::Escape` with Python's
//!   text, never a stack overflow, which aborts the process.
//! - What Python reads loads, on a test thread's 2 MiB stack: a chain of 500 merges, and merges
//!   nested 800 deep (within `MAX_DEPTH`).
//!
//! The limit itself is not pinned, as Python's depends on how deep its caller already is (the
//! recorder's 990 links load, 2000 do not): far from it, 500 links load and 5000 do not. The
//! golden's `anchors` section holds a chain of 100 merges and one of 10 `=` keys.
//!
//! These live in their own file because a stack overflow aborts the whole test binary; run one
//! with `cargo test -p vt-api --test pyyaml_recursion <name>` to see it alone.

mod scaling_support;

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use vt_api::pyyaml::libyaml::load;
use vt_api::pyyaml::{ErrorKind, Value};

/// The budget of a chain that loads (500 merges, 800 nested): a tenth of it under coverage. A
/// chain that escapes is checked by its growth instead.
const BUDGET: Duration = Duration::from_secs(1);

/// Python's `str()` of a `RecursionError`.
const RECURSION: &str = "maximum recursion depth exceeded";

/// A list of `links` mappings, each merging the one before, then a mapping merging the last: the
/// last is flattened first, so each flattens the one before it in turn.
fn merge_chain(links: usize) -> String {
    let mut text = String::from("- - &k1 {x: 1}\n");
    for link in 2..=links {
        let _ = writeln!(text, "  - &k{link} {{<<: *k{}}}", link - 1);
    }
    let _ = writeln!(text, "- {{<<: *k{links}}}");
    text
}

/// `links` mappings, each holding the one before under `=`, then `!!str` of the last.
fn value_chain(links: usize) -> String {
    let mut text = String::from("- &v1 {=: x}\n");
    for link in 2..=links {
        let _ = writeln!(text, "- &v{link} {{=: *v{}}}", link - 1);
    }
    let _ = writeln!(text, "- !!str {{=: *v{links}}}");
    text
}

fn escapes_as_recursion_error(name: &str, text: &str) {
    escaped_as_recursion_error(name, load(text));
}

fn escaped_as_recursion_error(name: &str, outcome: Result<Value, vt_api::pyyaml::YamlError>) {
    match outcome {
        Ok(value) => {
            // Printing or dropping a value this deep is not what is tested here.
            std::mem::forget(value);
            panic!("{name}: loaded where Python raised RecursionError");
        }
        Err(error) => {
            assert!(
                matches!(error.kind, ErrorKind::Escape),
                "{name}: a Yaml refusal ({:?}) where Python let RecursionError escape",
                error.problem
            );
            assert_eq!(error.problem.as_deref(), Some(RECURSION), "{name}");
        }
    }
}

/// A chain's escape takes time that grows at most linearly with its links: from 2,000 links to
/// 20,000 (both past the limit) about ten times as long, where flattening each link again for
/// each link takes a hundred times.
fn escapes_in_linear_time(what: &str, chain: fn(usize) -> String) {
    scaling_support::assert_grows_at_most(
        what,
        (2_000, 20_000),
        scaling_support::LINEAR_TEN_TIMES,
        |links| {
            let text = chain(links);
            let (took, outcome) = scaling_support::timed(|| load(&text));
            escaped_as_recursion_error(&format!("{links} {what}"), outcome);
            took
        },
    );
}

fn loaded_within_budget(name: &str, text: &str) -> Value {
    let started = Instant::now();
    let outcome = load(text);
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "{name}: took {elapsed:?}");
    match outcome {
        Ok(value) => value,
        Err(error) => panic!("{name}: refused, {:?}", error.problem),
    }
}

#[test]
fn a_chain_of_500_merges_loads_as_python() {
    let value = loaded_within_budget("500 merges", &merge_chain(500));
    let Value::Seq(items) = &value else {
        panic!("the chain does not load as a list");
    };
    assert_eq!(items.len(), 2);
    assert_eq!(items[1].py_str(), "{'x': 1}");
    let Value::Seq(links) = &items[0] else {
        panic!("the links do not load as a list");
    };
    assert_eq!(links.len(), 500);
    assert!(
        links.iter().all(|link| link.py_str() == "{'x': 1}"),
        "every link is {{'x': 1}}"
    );
}

#[test]
fn nested_merges_800_deep_load_as_python() {
    let text = format!("{}{{x: 1}}{}", "{<<: ".repeat(800), "}".repeat(800));
    let value = loaded_within_budget("800 nested merges", &text);
    assert_eq!(value.py_str(), "{'x': 1}");
}

#[test]
fn a_chain_of_5000_merges_escapes_as_python_recursion_error() {
    escapes_as_recursion_error("5000 merges", &merge_chain(5000));
}

#[test]
fn a_chain_of_20000_merges_escapes_without_overflowing_the_stack() {
    escapes_in_linear_time("merges", merge_chain);
}

#[test]
fn a_chain_of_5000_value_keys_escapes_as_python_recursion_error() {
    escapes_as_recursion_error("5000 value keys", &value_chain(5000));
    escapes_in_linear_time("value keys", value_chain);
}
