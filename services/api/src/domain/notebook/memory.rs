//! What the tutor knows about the learner at the start of a conversation, as `memory.py` builds
//! it: a short block, read from the learning folder once, that goes into the system prompt and
//! stays the same throughout.

use super::mistakes::KeyCount;
use super::progress::{GoalStatus, ProgressData};
use crate::pystr::{is_space, strip};

pub const MEMORY_MAX_CHARS: usize = 1500;

const HEADER: &str = "What you know about this learner from their learning folder:";
const LAST: &str = "- Last session: ";
const MOST: usize = 5;

fn sessions(count: i64) -> String {
    if count == 1 {
        format!("{count} session")
    } else {
        format!("{count} sessions")
    }
}

/// `memory_block`: `""` when there is nothing to say; at most [`MEMORY_MAX_CHARS`] characters,
/// the last session's summary shortened first.
#[must_use]
pub fn memory_block(
    progress: Option<&ProgressData>,
    counts: &[KeyCount],
    last_summary: Option<&str>,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(progress) = progress {
        let active: Vec<&str> = progress
            .goals
            .iter()
            .filter(|goal| goal.status == GoalStatus::Active)
            .map(|goal| goal.title.as_str())
            .take(MOST)
            .collect();
        if !active.is_empty() {
            lines.push(format!("- Goals: {}", active.join("; ")));
        }
        if let Some(focus) = progress.focus.as_deref() {
            let focus = strip(focus);
            if !focus.is_empty() {
                lines.push(format!("- Focus: {focus}"));
            }
        }
    }
    if !counts.is_empty() {
        let mistakes: Vec<String> = counts
            .iter()
            .take(MOST)
            .map(|count| format!("{} ({})", count.label, sessions(count.sessions)))
            .collect();
        lines.push(format!("- Recurring mistakes: {}", mistakes.join("; ")));
    }
    let mut summary = strip(last_summary.unwrap_or("")).to_owned();
    if lines.is_empty() && summary.is_empty() {
        return String::new();
    }
    let mut block = std::iter::once(HEADER.to_owned())
        .chain(lines)
        .collect::<Vec<_>>()
        .join("\n");
    if !summary.is_empty() {
        let used = block.chars().count() + 1 + LAST.chars().count();
        let room = i64::try_from(MEMORY_MAX_CHARS).unwrap_or(i64::MAX)
            - i64::try_from(used).unwrap_or(i64::MAX);
        if i64::try_from(summary.chars().count()).unwrap_or(i64::MAX) > room {
            summary = if room > 1 {
                let keep = usize::try_from(room - 1).unwrap_or(0);
                let cut: String = summary.chars().take(keep).collect();
                format!("{}…", cut.trim_end_matches(is_space))
            } else {
                String::new()
            };
        }
        if !summary.is_empty() {
            block.push('\n');
            block.push_str(LAST);
            block.push_str(&summary);
        }
    }
    block.chars().take(MEMORY_MAX_CHARS).collect()
}
