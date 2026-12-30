//! Pure format and selection rules for the shared Markdown files.
use super::memory_record::{Memory, MemoryKind};
use serde_yaml_ng::{Mapping, Value};
use std::{path::Path, time::SystemTime};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Document {
    pub fields: Mapping,
    pub body: String,
}

/// The index and the read-me are no records, however they are spelled.
pub(super) fn reserved(id: &str) -> bool {
    id.eq_ignore_ascii_case("memory") || id.eq_ignore_ascii_case("readme")
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !reserved(name)
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

pub(super) fn project_name(origin: Option<&str>, checkout: &Path) -> Option<String> {
    let name = match origin {
        Some(url) => {
            let url = url.trim().trim_end_matches('/');
            let (_, path) = url
                .split_once("://")
                .and_then(|(_, rest)| rest.split_once('/'))
                // SCP-style remote (including `git@host:repo.git`).
                .or_else(|| {
                    (!url.contains("://"))
                        .then(|| url.split_once(':'))
                        .flatten()
                })
                .unwrap_or(("", url));
            let last = path.rsplit('/').next()?;
            last.strip_suffix(".git").unwrap_or(last)
        }
        None => checkout.file_name()?.to_str()?,
    }
    .to_ascii_lowercase();
    valid_name(&name).then_some(name)
}

pub(super) fn parse_document(input: &str) -> Result<Document, &'static str> {
    let mut lines = input.split_inclusive('\n');
    let opening = lines
        .next()
        .filter(|line| strip_eol(line) == "---")
        .ok_or("missing front matter")?;
    let yaml_start = opening.len();
    let mut end = yaml_start;
    for line in lines {
        if strip_eol(line) == "---" {
            let yaml = &input[yaml_start..end];
            let fields = serde_yaml_ng::from_str(yaml)
                .or_else(|_| serde_yaml_ng::from_str(&quote_plain_values(yaml)))
                .map_err(|_| "invalid front matter")?;
            return Ok(Document {
                fields,
                body: input[end + line.len()..].to_owned(),
            });
        }
        end += line.len();
    }
    Err("missing closing delimiter")
}

/// Agents write `description: rule: detail` by hand, which YAML refuses.
/// Such a value is taken as the text it was meant to be.
fn quote_plain_values(yaml: &str) -> String {
    yaml.split('\n')
        .map(|line| quote_plain_value(strip_eol(line)).unwrap_or_else(|| line.to_owned()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn quote_plain_value(line: &str) -> Option<String> {
    let (key, value) = line.split_once(": ")?;
    let name = key.trim_start();
    let plain_key = !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    let value = value.trim();
    let text = !value.starts_with(['"', '\'', '[', '{', '|', '>', '&', '*']);
    // A comment behind a value is valid YAML and stays one.
    let before = value.split(" #").next().unwrap_or(value).trim_end();
    let broken = before.contains(": ")
        || before.ends_with(':')
        || before.starts_with(['`', '@', '%']);
    let quoted = serde_json::to_string(value).ok()?;
    (plain_key && text && broken).then(|| format!("{key}: {quoted}"))
}

fn strip_eol(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

pub(super) fn render_document(
    fields: &Mapping,
    body: &str,
) -> Result<String, serde_yaml_ng::Error> {
    let yaml = serde_yaml_ng::to_string(fields)?;
    Ok(format!("---\n{yaml}---\n\n{}\n", body.trim_end()))
}

pub(super) fn value<'a>(fields: &'a Mapping, key: &str) -> Option<&'a Value> {
    fields
        .get(key)
        .or_else(|| fields.get("metadata")?.as_mapping()?.get(key))
}

const RECORD_KEYS: &[&str] = &[
    "kind", "source", "anchors", "until", "check", "root", "commit", "from", "at",
];

pub(super) fn memory_from_document(
    document: &Document,
    id: &str,
) -> Result<Memory, serde_yaml_ng::Error> {
    let mut record = Mapping::new();
    for &key in RECORD_KEYS {
        if let Some(v) = value(&document.fields, key) {
            record.insert(key.into(), v.clone());
        }
    }
    // The file name addresses the record, and the body is the editable text.
    record.insert("id".into(), id.into());
    let text = document.body.trim();
    record.insert("text".into(), text.into());
    let kind = record
        .get("kind")
        .or_else(|| value(&document.fields, "type"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let kind = match kind {
        "code" => MemoryKind::Code,
        "decision" => MemoryKind::Decision,
        "lesson" => MemoryKind::Lesson,
        _ => MemoryKind::Fact,
    };
    record.insert("kind".into(), serde_yaml_ng::to_value(kind)?);
    record.entry("from".into()).or_insert("file".into());
    record
        .entry("anchors".into())
        .or_insert(Value::Sequence(vec![]));
    if let Some(Value::Sequence(anchors)) = record.get_mut("anchors") {
        for anchor in anchors {
            if let Some(file) = anchor.as_str() {
                let mut map = Mapping::new();
                map.insert("file".into(), file.into());
                map.insert("fragments".into(), Value::Sequence(vec![]));
                *anchor = Value::Mapping(map);
            }
        }
    }
    serde_yaml_ng::from_value(Value::Mapping(record))
}

pub(super) fn record_fields(
    previous: Option<Mapping>,
    memory: &Memory,
    date: &str,
) -> Result<Mapping, serde_yaml_ng::Error> {
    let mut fields = previous.unwrap_or_default();
    for (key, default) in [
        ("name", memory.id.as_str()),
        (
            "description",
            memory.text.lines().next().unwrap_or_default(),
        ),
        (
            "type",
            if memory.kind == MemoryKind::Lesson {
                "feedback"
            } else {
                "project"
            },
        ),
    ] {
        if value(&fields, key).is_none() {
            set_field(&mut fields, key, Some(default.into()));
        }
    }
    set_field(&mut fields, "modified", Some(date.into()));
    if let Value::Mapping(known) = serde_yaml_ng::to_value(memory)? {
        for &key in RECORD_KEYS {
            set_field(&mut fields, key, known.get(key).cloned());
        }
    }
    Ok(fields)
}

fn set_field(fields: &mut Mapping, key: &str, value: Option<Value>) {
    let nested = fields.get("metadata").is_some_and(Value::is_mapping);
    let top = fields.contains_key(key);
    if let Some(map) = fields.get_mut("metadata").and_then(Value::as_mapping_mut)
        && (!top || map.contains_key(key))
    {
        match &value {
            Some(value) => {
                map.insert(key.into(), value.clone());
            }
            None => {
                map.remove(key);
            }
        }
    }
    if top || !nested {
        match value {
            Some(value) => {
                fields.insert(key.into(), value);
            }
            None => {
                fields.remove(key);
            }
        }
    }
}

pub(super) fn index_line(fields: &Mapping, file: &str) -> String {
    let title = value(fields, "name")
        .and_then(Value::as_str)
        .unwrap_or(file);
    let title = title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('\\', "\\\\")
        .replace(']', "\\]");
    let desc = value(fields, "description")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let desc = desc.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("- [{title}]({file}): {desc}")
}

pub(super) fn linked_file(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("- [")?;
    let (end, _) = rest.match_indices("](").find(|(at, _)| {
        rest.as_bytes()[..*at]
            .iter()
            .rev()
            .take_while(|&&b| b == b'\\')
            .count()
            % 2
            == 0
    })?;
    let (file, _) = rest[end + 2..].split_once(')')?;
    let id = file.strip_suffix(".md")?;
    (!id.is_empty()
        && !id.starts_with('.')
        && !id.contains(['/', '\\'])
        && !id.chars().any(char::is_control)
        && !reserved(id))
    .then_some(file)
}

pub(super) fn edit_index(before: &[u8], file: &str, replacement: Option<&str>) -> Vec<u8> {
    let mut out = Vec::with_capacity(before.len());
    let mut found = false;
    for line in before.split_inclusive(|b| *b == b'\n') {
        if std::str::from_utf8(line).ok().and_then(linked_file) == Some(file) {
            if !found && let Some(replacement) = replacement {
                out.extend(replacement.as_bytes());
                if line.ends_with(b"\r\n") {
                    out.extend(b"\r\n");
                } else if line.ends_with(b"\n") {
                    out.push(b'\n');
                }
            }
            found = true;
        } else {
            out.extend(line);
        }
    }
    if !found && let Some(replacement) = replacement {
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        out.extend(replacement.as_bytes());
        out.push(b'\n');
    }
    out
}

pub(super) fn date_key(date: &str) -> u32 {
    date.get(..10)
        .and_then(|date| chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok())
        .and_then(|date| date.format("%Y%m%d").to_string().parse().ok())
        .unwrap_or_default()
}

pub(super) type BriefRow = (u32, SystemTime, String);

pub(super) fn render_brief(
    project: &str,
    mut own: Vec<BriefRow>,
    mut common: Vec<BriefRow>,
    limit: usize,
) -> String {
    for rows in [&mut own, &mut common] {
        rows.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
    }
    let header = format!("project: {project}\n");
    if header.chars().count() > limit {
        return header.chars().take(limit).collect();
    }
    let total = own.len() + common.len();
    let budget = limit.saturating_sub(format!("left out: {total}\n").len());
    let mut used = header.chars().count();
    let mut output = header;
    let mut omitted = 0;
    for (_, _, row) in own.into_iter().chain(common) {
        let len = row.chars().count() + 1;
        if len > budget.saturating_sub(used) {
            omitted += 1;
            continue;
        }
        used += len;
        output.push_str(&row);
        output.push('\n');
    }
    let foot = format!("left out: {omitted}\n");
    if omitted > 0 && foot.len() <= limit - used {
        output.push_str(&foot);
    }
    output
}

#[cfg(test)]
#[path = "memory_format_tests.rs"]
mod tests;
