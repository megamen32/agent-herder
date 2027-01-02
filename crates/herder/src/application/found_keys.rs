//! Keys in what an agent reads, recognised by their shape: `sk-…`, `ghp_…`, a
//! private key. The agent sees the mark `<secret:found-KIND-ID>` instead, and
//! the mark becomes the key again where the agent uses it. Pure. The list and
//! the rules are those of BezHands (`go-hub/internal/hub/found_keys.go`): copy
//! `found_key_shapes.json` from there, do not change it here.

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::sync::LazyLock;

#[derive(Deserialize)]
struct Shape {
    kind: String,
    /// Text without which the expression cannot match.
    anchor: String,
    /// The key is group 1, or the whole match.
    re: String,
    #[serde(skip)]
    compiled: std::sync::OnceLock<Regex>,
}

static SHAPES: LazyLock<Vec<Shape>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("found_key_shapes.json")).expect("the list of key shapes")
});

static MARK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<secret:(found-[a-z-]+-[0-9a-f]{10})>").expect("mark"));
static ESCAPED_LINE_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\\+r)?\\+n").expect("line end"));

/// Parts of keys in documentation and tests.
const SAMPLE_WORDS: [&str; 11] = [
    "example",
    "xxxx",
    "0123456789",
    "1234567890",
    "abcdefgh",
    "your",
    "dummy",
    "fake",
    "placeholder",
    "redacted",
    "synthetic",
];

pub fn mark_text(name: &str) -> String {
    format!("<secret:{name}>")
}

/// Replaces every key in `text` with what `mark` returns for its kind and
/// value. `None` leaves the key as it is.
pub fn hide(text: &str, mark: &mut dyn FnMut(&str, &str) -> Option<String>) -> String {
    let mut text = text.to_owned();
    for shape in SHAPES.iter() {
        if !text.contains(&shape.anchor) {
            continue;
        }
        let re = shape
            .compiled
            .get_or_init(|| Regex::new(&shape.re).expect("key shape"));
        let (mut out, mut at) = (String::new(), 0);
        for found in re.captures_iter(&text) {
            let whole = found.get(0).expect("match");
            let key = found.get(1).unwrap_or(whole);
            if !starts_at(&text, whole.start())
                || !ends_at(&text, key.end())
                || !looks_real(&shape.kind, key.as_str())
            {
                continue;
            }
            if let Some(mark) = mark(&shape.kind, &plain_value(key.as_str())) {
                out.push_str(&text[at..key.start()]);
                out.push_str(&mark);
                at = key.end();
            }
        }
        if at > 0 {
            out.push_str(&text[at..]);
            text = out;
        }
    }
    text
}

fn key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// Refuses a match inside a longer word, such as `disk-…`. A letter after a
/// backslash belongs to an escape such as `\n` in text that holds JSON.
fn starts_at(text: &str, at: usize) -> bool {
    let bytes = text.as_bytes();
    at == 0
        || !key_byte(bytes[at - 1])
        || (at > 1 && bytes[at - 2] == b'\\' && b"nrt".contains(&bytes[at - 1]))
}

fn ends_at(text: &str, at: usize) -> bool {
    text.as_bytes().get(at).is_none_or(|byte| !key_byte(*byte))
}

/// Keeps words, identifiers and sample keys visible: a random key has letters,
/// digits and many different characters.
fn looks_real(kind: &str, value: &str) -> bool {
    let low = value.to_lowercase();
    if SAMPLE_WORDS.iter().any(|word| low.contains(word)) {
        return false;
    }
    let different = value
        .chars()
        .collect::<std::collections::HashSet<_>>()
        .len();
    if kind == "private-key" {
        return different > 30;
    }
    different >= 10
        && value.chars().any(char::is_alphabetic)
        && value.chars().any(|c| c.is_ascii_digit())
}

/// Gives a private key its line ends back when it stood in JSON.
fn plain_value(value: &str) -> String {
    if value.contains('\n') {
        value.to_owned()
    } else {
        ESCAPED_LINE_END.replace_all(value, "\n").into_owned()
    }
}

/// Puts the keys back in place of their marks. The second part is the first
/// mark that `lookup` does not know.
pub fn fill(
    text: &str,
    lookup: &mut dyn FnMut(&str) -> Option<String>,
) -> (String, Option<String>) {
    let mut unknown = None;
    let filled = MARK.replace_all(text, |mark: &regex::Captures| {
        lookup(&mark[1]).unwrap_or_else(|| {
            unknown.get_or_insert_with(|| mark[1].to_owned());
            mark[0].to_owned()
        })
    });
    (filled.into_owned(), unknown)
}

pub fn has_mark(text: &str) -> bool {
    MARK.is_match(text)
}

/// A copy of a JSON value with every text replaced.
pub fn map_strings(value: &Value, change: &mut dyn FnMut(&str) -> String) -> Value {
    match value {
        Value::String(text) => Value::String(change(text)),
        Value::Array(items) => items.iter().map(|item| map_strings(item, change)).collect(),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, item)| (name.clone(), map_strings(item, change)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Redact text in a native snapshot without rewriting its record separators or
/// its non-UTF-8 bytes.
pub fn map_text_bytes(bytes: &[u8], change: &mut dyn FnMut(&str) -> String) -> Vec<u8> {
    let mut result = Vec::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        result.extend_from_slice(change(chunk.valid()).as_bytes());
        result.extend_from_slice(chunk.invalid());
    }
    result
}

#[cfg(test)]
#[path = "found_keys_tests.rs"]
pub(crate) mod tests;
