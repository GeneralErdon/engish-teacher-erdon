//! Guides, as `guides.py` writes them: reference pages the Material task writes in Markdown. The
//! code owns the front matter, the file name and the folder; the body is model output, stored as
//! given (the UI sanitises it).

use chrono::NaiveDate;

use super::frontmatter::join_front_matter;
use crate::pydatetime::date_isoformat;
use crate::pystr::{split_whitespace, splitlines};
use crate::pyyaml::Value;

/// The longest guide body kept, in characters.
pub const GUIDE_MAX_CHARS: usize = 20_000;

const SHORTENED: &str = "\n\n*(shortened)*";

/// `_without_front_matter`: `body` without one leading `---` block, which the model may have
/// added on its own.
fn without_front_matter(body: &str) -> &str {
    let lines = splitlines(body, true);
    let Some(first) = lines.first() else {
        return body;
    };
    if first.trim_end_matches(['\r', '\n']) != "---" {
        return body;
    }
    let mut offset = first.len();
    for line in lines.iter().skip(1) {
        offset += line.len();
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return &body[offset..];
        }
    }
    body
}

/// `render_guide`: the guide's file, its heading on one line, its body cut at
/// [`GUIDE_MAX_CHARS`].
#[must_use]
pub fn render_guide(
    title: &str,
    category: &str,
    body: &str,
    request: Option<&str>,
    created: NaiveDate,
) -> String {
    let heading = split_whitespace(title).join(" ");
    let mut content = without_front_matter(body.trim_start_matches('\n'))
        .trim_start_matches('\n')
        .to_owned();
    if content.chars().count() > GUIDE_MAX_CHARS {
        content = content.chars().take(GUIDE_MAX_CHARS).collect();
        content.push_str(SHORTENED);
    }
    if !content.starts_with("# ") {
        content = format!("# {heading}\n\n{content}");
    }
    if !content.ends_with('\n') {
        content.push('\n');
    }
    let mut meta = vec![
        ("type".to_owned(), Value::Str("guide".to_owned())),
        ("title".to_owned(), Value::Str(title.to_owned())),
        ("category".to_owned(), Value::Str(category.to_owned())),
        ("created".to_owned(), Value::Str(date_isoformat(created))),
    ];
    if let Some(request) = request {
        meta.push(("request".to_owned(), Value::Str(request.to_owned())));
    }
    // Every value is a string, which `_dump` always writes.
    join_front_matter(&meta, &format!("\n{content}")).unwrap_or_default()
}
