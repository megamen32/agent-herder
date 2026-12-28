//! Project memory as lines of a topic file. Letters are a journal; a memory record is the present state:
//! a later line with the same id replaces it, and the file keeps the history.
//! What a record is tied to decides when to doubt it: knowledge of code to the fragments it describes, an
//! owner's decision to the owner's words, an outside fact to a date or a check.

use super::decide::{Code, validate_member};
use super::model::{Channel, Entry, MAX_TEXT_BYTES};
use super::parse::render_entry;
use serde::{Deserialize, Serialize};

pub const MAX_ANCHORS: usize = 10;
pub const MAX_FRAGMENT_BYTES: usize = 4 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    /// Knowledge about code, tied to fragments of files.
    Code,
    /// The owner decided it; only another decision of the owner changes it.
    Decision,
    /// A rule from earlier work that the hand-out gives to half of the items, to see whether it helps.
    Lesson,
    /// A fact outside the code: limits, servers, services.
    #[default]
    Fact,
}

/// A place in a file, found by its text and not by a line number.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    /// Path from the project root.
    pub file: String,
    pub fragment: String,
}

/// One `memory` line. With `text` it sets the whole record; without it, it confirms that the record still
/// holds for `anchors`, or removes it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryLine {
    pub from: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<MemoryKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchors: Vec<Anchor>,
    /// RFC 3339 time after which a fact is doubted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// A command an agent runs itself to check a fact. Herder never runs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// Project root on herder's machine, where the anchors were taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// An anchor with every text of the fragment for which the record was confirmed, the newest last. Two
/// branches with different texts then do not ask about the same record in turns.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Bound {
    pub file: String,
    pub fragments: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Memory {
    pub id: String,
    pub text: String,
    pub kind: MemoryKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub anchors: Vec<Bound>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// Limits shared by tools and hand-written lines.
pub fn check_memory_line(line: &MemoryLine) -> Result<(), Code> {
    validate_member(&line.from)?;
    if line.id.is_empty() || line.id.len() > 128 || line.id.chars().any(char::is_control) {
        return Err("invalid_memory_id");
    }
    if line.text.as_ref().is_some_and(|text| text.trim().is_empty()) {
        return Err("empty_text");
    }
    let long = |text: &Option<String>| text.as_ref().is_some_and(|text| text.len() > MAX_TEXT_BYTES);
    if long(&line.text) || long(&line.source) || long(&line.check) {
        return Err("text_too_long");
    }
    if line.anchors.len() > MAX_ANCHORS {
        return Err("too_many_anchors");
    }
    for anchor in &line.anchors {
        if anchor.fragment.trim().is_empty() || anchor.fragment.len() > MAX_FRAGMENT_BYTES {
            return Err("invalid_fragment");
        }
        let inside = !anchor.file.is_empty()
            && std::path::Path::new(&anchor.file)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)));
        if !inside {
            return Err("file_must_be_relative");
        }
    }
    if line.until.as_ref().is_some_and(|until| chrono::DateTime::parse_from_rfc3339(until).is_err()) {
        return Err("invalid_until");
    }
    Ok(())
}

/// Lines two fragments share, indentation aside.
fn shared_lines(one: &str, other: &str) -> usize {
    let lines = |text: &str| -> std::collections::HashSet<String> {
        text.lines().map(|line| line.trim().to_owned()).filter(|line| !line.is_empty()).collect()
    };
    lines(one).intersection(&lines(other)).count()
}

/// The anchors after a confirmation. Each given fragment becomes the present text of the anchor in its file,
/// the most alike one when a file has several. A lone anchor confirmed in another file has moved there; any
/// other new file is one more anchor.
fn confirmed(mut bounds: Vec<Bound>, given: Vec<Anchor>) -> Vec<Bound> {
    if let ([only], [anchor]) = (bounds.as_slice(), given.as_slice())
        && only.file != anchor.file
    {
        bounds.clear();
    }
    let mut answered = vec![false; bounds.len()];
    for Anchor { file, fragment } in given {
        let alike = |bound: &Bound| bound.fragments.iter().map(|known| shared_lines(known, &fragment)).max();
        let place = (0..answered.len())
            .rev()
            .filter(|at| !answered[*at] && bounds[*at].file == file)
            .max_by_key(|at| alike(&bounds[*at]));
        match place {
            Some(at) => {
                answered[at] = true;
                bounds[at].fragments.retain(|known| *known != fragment);
                bounds[at].fragments.push(fragment);
            }
            None => bounds.push(Bound { file, fragments: vec![fragment] }),
        }
    }
    bounds
}

/// The record after a line: `Ok(None)` when the line removes it.
pub fn next_memory(current: Option<&Memory>, line: MemoryLine) -> Result<Option<Memory>, Code> {
    let decided = current.filter(|memory| memory.kind == MemoryKind::Decision);
    let changes = line.removed || line.text.is_some();
    if let Some(decided) = decided
        && changes
        && (line.source.is_none() || line.source == decided.source)
    {
        // An owner's decision stands until the owner says otherwise.
        return Err("decision_needs_new_source");
    }
    if line.removed {
        return current.map(|_| None).ok_or("memory_not_found");
    }
    if let Some(text) = line.text {
        let kind = line.kind.or(current.map(|memory| memory.kind)).unwrap_or(match line.anchors.is_empty() {
            true => MemoryKind::Fact,
            false => MemoryKind::Code,
        });
        match kind {
            MemoryKind::Code if line.anchors.is_empty() => return Err("code_needs_anchors"),
            MemoryKind::Decision if line.source.is_none() => return Err("decision_needs_source"),
            MemoryKind::Lesson if line.source.is_none() => return Err("lesson_needs_source"),
            _ => {}
        }
        return Ok(Some(Memory {
            id: line.id,
            text,
            kind,
            source: line.source,
            anchors: line.anchors.into_iter().map(|a| Bound { file: a.file, fragments: vec![a.fragment] }).collect(),
            until: line.until,
            check: line.check,
            root: line.root,
            commit: line.commit,
            from: line.from,
            at: line.at,
        }));
    }
    let mut memory = current.ok_or("memory_not_found")?.clone();
    if line.anchors.is_empty() && line.until.is_none() {
        return Err("nothing_to_confirm");
    }
    memory.anchors = confirmed(memory.anchors, line.anchors);
    memory.until = line.until.or(memory.until);
    memory.root = line.root.or(memory.root);
    memory.commit = line.commit.or(memory.commit);
    memory.at = line.at.or(memory.at);
    Ok(Some(memory))
}

/// Decides a change: the record it leads to (none when removed) and the line to append.
pub fn decide_memory(channel: &Channel, line: MemoryLine) -> Result<(Option<Memory>, String), Code> {
    check_memory_line(&line)?;
    let next = next_memory(channel.memory.get(&line.id), line.clone())?;
    Ok((next, render_entry(&Entry::Memory(line))))
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
