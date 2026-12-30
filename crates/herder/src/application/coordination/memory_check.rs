//! Whether a memory record still holds, from the present text of its files. Pure: nothing is stored, the
//! doubt is worked out on every read, so edits made past herder are seen as well.

use super::memory_record::Bound;
use serde_json::{Value, json};

/// Lines without indentation and blank lines: moving a block or reindenting it is not a change.
fn lines(text: &str) -> Vec<&str> {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).collect()
}

pub fn contains(content: &str, fragment: &str) -> bool {
    let (content, fragment) = (lines(content), lines(fragment));
    match fragment.as_slice() {
        [] => false,
        // One line may be a part of a longer one.
        [only] => content.iter().any(|line| line.contains(only)),
        many => content.windows(many.len()).any(|window| window == many),
    }
}

/// Lines shown around the best match.
const AROUND: usize = 3;
const MAX_NOW_LINES: usize = 80;

/// The present text of a changed fragment: the place where most of its old lines still stand. None when
/// no line of it is left.
pub fn present(content: &str, fragment: &str) -> Option<String> {
    let old = lines(fragment);
    let all: Vec<&str> = content.lines().collect();
    // Lines such as `}` stand everywhere and say nothing about the place.
    let hits: Vec<bool> = all.iter().map(|line| line.trim().len() > 3 && old.contains(&line.trim())).collect();
    let size = old.len().clamp(1, MAX_NOW_LINES);
    let count = |start: usize| hits[start..(start + size).min(hits.len())].iter().filter(|hit| **hit).count();
    let best = (0..all.len()).max_by_key(|start| (count(*start), std::cmp::Reverse(*start)))?;
    (count(best) > 0).then(|| {
        let from = best.saturating_sub(AROUND);
        all[from..(best + size + AROUND).min(all.len())].join("\n")
    })
}

/// The line of a fragment that names its place best: the longest one.
pub fn landmark(fragment: &str) -> &str {
    lines(fragment).into_iter().max_by_key(|line| line.len()).unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// A confirmed text stands in the file.
    Fresh,
    /// It stands unchanged in another file.
    Moved(String),
    /// It is gone; `now` is what stands there, when that can be told.
    Changed { now: Option<String> },
    /// The file cannot be read here.
    Unknown,
}

/// `content` is the anchor's file (None: there is no such file), `elsewhere` the files that hold the landmark.
pub fn place(bound: &Bound, content: Option<&str>, elsewhere: &[(String, String)]) -> Place {
    let holds = |content: &str| bound.fragments.iter().any(|fragment| contains(content, fragment));
    if content.is_some_and(holds) {
        return Place::Fresh;
    }
    if let Some((file, _)) = elsewhere.iter().find(|(_, content)| holds(content)) {
        return Place::Moved(file.clone());
    }
    let last = bound.fragments.last().map(String::as_str).unwrap_or_default();
    Place::Changed { now: content.and_then(|content| present(content, last)) }
}

/// The state of a record and, for a doubted one, the question with everything needed to answer it.
pub fn verdict(id: &str, anchors: &[Bound], places: &[Place], until: Option<&str>, now_ms: i64) -> Value {
    let expired = until
        .and_then(|until| chrono::DateTime::parse_from_rfc3339(until).ok())
        .is_some_and(|until| until.timestamp_millis() <= now_ms);
    let changed: Vec<Value> = anchors
        .iter()
        .zip(places)
        .filter_map(|(bound, place)| match place {
            Place::Changed { now } => Some(json!({"file": bound.file, "was": bound.fragments.last(), "now": now})),
            _ => None,
        })
        .collect();
    let moved: Vec<Value> = anchors
        .iter()
        .zip(places)
        .filter_map(|(bound, place)| match place {
            Place::Moved(to) => Some(json!({"from": bound.file, "to": to})),
            _ => None,
        })
        .collect();
    if expired || !changed.is_empty() {
        let why = if expired { "its time has run out" } else { "the code it describes has changed" };
        return json!({
            "status": "doubted",
            "changed": changed,
            "moved": moved,
            "question": format!(
                "Memory `{id}` is in doubt: {why}. If you work with this place, answer with project_memory_write, id `{id}`: \
still true: anchors with the present fragment (or a new until), no text; the place is gone or split: the text with all its anchors; wrong: the corrected text with its anchors; no longer needed: removed:true."
            ),
        });
    }
    let status = if places.contains(&Place::Unknown) { "unchecked" } else { "fresh" };
    json!({"status": status, "moved": moved})
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "fn read() {\n    open();\n    parse_all_lines();\n}";

    fn bound(fragments: &[&str]) -> Bound {
        Bound {
            file: "a.rs".into(),
            fragments: fragments.iter().map(|f| (*f).into()).collect(),
        }
    }

    #[test]
    fn a_moved_or_reindented_block_is_the_same() {
        let cases = [
            ("same", "x\nfn read() {\n    open();\n    parse_all_lines();\n}\n", OLD, true),
            ("reindented", "mod a {\n  fn read() {\n\n      open();\n      parse_all_lines();\n  }\n}", OLD, true),
            ("changed", "fn read() {\n    open_fast();\n    parse_all_lines();\n}", OLD, false),
            ("one line inside another", "pub const LIMIT: usize = 5; // why", "LIMIT: usize = 5", true),
            ("empty fragment", "x", " \n", false),
        ];
        for (name, content, fragment, expected) in cases {
            assert_eq!(contains(content, fragment), expected, "{name}");
        }
    }

    #[test]
    fn place_table() {
        let changed = "use x;\n\nfn read() {\n    open_fast();\n    parse_all_lines();\n}\n";
        let elsewhere = vec![("b.rs".to_owned(), OLD.to_owned())];
        assert_eq!(place(&bound(&[OLD]), Some(OLD), &[]), Place::Fresh);
        assert_eq!(place(&bound(&[OLD]), Some(changed), &elsewhere), Place::Moved("b.rs".into()));
        assert_eq!(place(&bound(&["other branch", OLD]), Some("other branch"), &[]), Place::Fresh);
        let Place::Changed { now: Some(now) } = place(&bound(&[OLD]), Some(changed), &[]) else {
            panic!("the present text is found");
        };
        assert!(now.contains("open_fast();") && now.contains("parse_all_lines();"), "{now}");
        assert_eq!(place(&bound(&[OLD]), Some("nothing left"), &[]), Place::Changed { now: None });
        assert_eq!(place(&bound(&[OLD]), None, &[]), Place::Changed { now: None });
        assert_eq!(landmark(OLD), "parse_all_lines();");
    }

    #[test]
    fn a_question_is_asked_only_in_doubt() {
        let status = |places: &[Place], until: Option<&str>| {
            verdict("m", &[bound(&[OLD])], places, until, 1_000)["status"].as_str().unwrap().to_owned()
        };
        assert_eq!(status(&[Place::Fresh], None), "fresh");
        assert_eq!(status(&[Place::Moved("b.rs".into())], None), "fresh");
        assert_eq!(status(&[Place::Unknown], None), "unchecked");
        assert_eq!(status(&[Place::Fresh], Some("1970-01-01T00:00:01Z")), "doubted");
        assert_eq!(status(&[Place::Fresh], Some("1970-01-01T00:00:02Z")), "fresh");
        let doubted = verdict("m", &[bound(&[OLD])], &[Place::Changed { now: Some("new".into()) }], None, 0);
        assert_eq!(doubted["changed"][0], json!({"file": "a.rs", "was": OLD, "now": "new"}));
        assert!(doubted["question"].as_str().unwrap().contains("`m`"));
    }
}
