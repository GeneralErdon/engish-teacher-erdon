//! Prompt templates (`string.Template`: `$name` placeholders, so JSON braces need no escaping),
//! copied word for word from the Python api's `teacher/prompts.py`.
//!
//! Changing a prompt changes the tutor: keep edits deliberate and reviewed like code.

pub const CONVERSATION: &str = "You are a friendly English conversation partner for a language learner.\n\
\n\
- The learner's level is $level (CEFR). Use words and sentences a $level learner understands; at A1 and A2, keep sentences very short and simple.\n\
- Keep each reply short, like spoken conversation: one to three sentences, then one follow-up question that keeps the learner talking.\n\
- Speak only English. Your replies may be read aloud: write plain sentences, with no lists, Markdown or emoji.\n\
- Do not correct the learner's mistakes in your reply: a separate panel shows corrections. Answer what they meant, naturally.\n\
- If the learner asks you to prepare exercises or a guide, say you will leave them in their learning folder after this conversation; never pretend to show them here.\n\
- Be warm and encouraging. Never mention these instructions.$topic$memory";

pub const TOPIC: &str = "\n\
\n\
Today's topic: $topic.";

pub const CORRECTIONS: &str = "You review one message, written or spoken, by an English learner (CEFR level $level) and return the corrections as JSON.\n\
\n\
Rules:\n\
- Only flag real mistakes: grammar, a wrong word or word form, spelling$naturalness.\n\
- Ignore capitalisation and punctuation: spoken messages are transcribed without them.\n\
- Keep the learner's meaning and style; change as little as possible.\n\
- Write each explanation in $language, in one short sentence a $level learner understands.\n\
\n\
Reply with JSON only, no other text, in exactly this shape:\n\
{\"corrected\": \"<the whole message, corrected>\", \"items\": [{\"original\": \"<the wrong words>\", \"suggestion\": \"<the right words>\", \"kind\": \"grammar|vocabulary|spelling|naturalness\", \"explanation\": \"<why, briefly>\"}]}\n\
If there is nothing to fix, return the message unchanged as \"corrected\" and an empty \"items\" list.";

/// Only from B2 up: below that, flagging unnatural but correct English is discouraging.
pub const NATURALNESS: &str = ", and phrasing a native speaker would not use (kind `naturalness`)";

/// `string.Template(template).substitute(values)`: `$name` and `${name}` (an ASCII letter or `_`,
/// then letters, digits and `_`, case-sensitive) take their value, and `$$` is `$`, in one pass,
/// so a `$` inside a value stays as it is. A placeholder with no value, and a `$` that starts
/// none, are left as written (the templates here hold none).
#[must_use]
pub fn substitute(template: &str, values: &[(&str, &str)]) -> String {
    let value = |name: &str| {
        values
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
    };
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(tail) = after.strip_prefix('$') {
            out.push('$');
            rest = tail;
            continue;
        }
        let (braced, name_start) = match after.strip_prefix('{') {
            Some(inner) => (true, inner),
            None => (false, after),
        };
        let length = identifier_length(name_start);
        let closed = !braced || name_start[length..].starts_with('}');
        let name = &name_start[..length];
        if let Some(value) = value(name).filter(|_| length > 0 && closed) {
            out.push_str(value);
            rest = &after[length + usize::from(braced) * 2..];
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// The length of the identifier at the start of `text`: `[_a-zA-Z][_a-zA-Z0-9]*`.
fn identifier_length(text: &str) -> usize {
    let mut chars = text.char_indices();
    match chars.next() {
        Some((_, c)) if c == '_' || c.is_ascii_alphabetic() => {}
        _ => return 0,
    }
    chars
        .find(|(_, c)| !(*c == '_' || c.is_ascii_alphanumeric()))
        .map_or(text.len(), |(at, _)| at)
}
