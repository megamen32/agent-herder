//! Daily shared-memory maintenance. The model proposes; this module owns the format and policy.
use super::memory_format::{index_line, parse_document, render_document, valid_name, value};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use serde_yaml_ng::Mapping;
use std::collections::{BTreeMap, BTreeSet};

pub mod disk;
#[cfg(test)]
mod policy_tests;

pub const DAY: u64 = 86_400_000;
pub const INDEX: &str = "MEMORY.md";
pub const MAX_RECORD: usize = 32 * 1024;
pub type Files = BTreeMap<String, String>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    added: usize,
    rewritten: usize,
    deleted: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Evidence {
    // References are made by the host, never accepted as URLs from the model.
    pub link: String,
    pub at: u64,
    pub owner: bool,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum Change {
    Add {
        file: String,
        reason: String,
        fact: Fact,
    },
    Rewrite {
        file: String,
        reason: String,
        fact: Fact,
    },
    Delete {
        file: String,
        reason: String,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fact {
    title: String,
    description: String,
    body: String,
    kind: Kind,
    source: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Decision,
    Trap,
    Correction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Edit {
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub counts: Counts,
    pub edits: BTreeMap<String, Edit>,
}

pub fn record_name(file: &str) -> bool {
    file.strip_suffix(".md").is_some_and(valid_name)
}

/// This is detection, not a proof that prose contains no secrets. Do not copy
/// credentials, even when they are not shaped like common provider tokens.
pub fn secret_shaped(text: &str) -> bool {
    use std::sync::LazyLock;
    static SECRET: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
        r"(?i)-----BEGIN [^\n-]{0,40}PRIVATE KEY-----|",
        r"\b(?:sk[-_](?:proj-|ant-|live-|test-)?[a-z0-9_-]{16,}|(?:gh[pousr]_|github_pat_|xox[baprs]-|AIza|ASIA|AKIA)[a-z0-9_-]{16,})\b|",
        r"\b[a-f0-9]{64}\b|\beyJ[a-z0-9_-]{8,}\.[a-z0-9_-]{8,}\.[a-z0-9_-]{8,}\b|",
        r#"\bBearer\s+[a-z0-9._~+/-]{12,}|\b[a-z][a-z0-9+.-]*://[^\s/:@]+:[^\s/@]+@|"#,
        r#"(?:^|[\s{,])["']?(?:[a-z0-9_-]*(?:api[_-]?key|secret[_-]?key|password|access[_-]?token|client[_-]?secret))["']?\s*[:=]\s*["']?[^\s"',}{`]{8,}"#,
    )).expect("constant memory secret patterns")
    });
    SECRET.is_match(text)
}

pub fn due(now: u64, baseline_at: u64, changed: usize) -> bool {
    now.saturating_sub(baseline_at) >= DAY && changed >= 10
}

pub fn changed_records(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> usize {
    before
        .keys()
        .chain(after.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|key| before.get(*key) != after.get(*key))
        .count()
}

/// Legacy files do not reliably use type:user for owner decisions. Do not let
/// a model reclassify them. A maintainer can explicitly mark a legacy non-decision.
pub fn protected(fields: &Mapping) -> bool {
    value(fields, "type").and_then(|v| v.as_str()) == Some("user")
        || value(fields, "kind").and_then(|v| v.as_str()) == Some("decision")
        || value(fields, "owner_decision").and_then(|v| v.as_bool()) != Some(false)
}

fn safe_line(text: &str, max: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= max
        && !text.chars().any(char::is_control)
        && !secret_shaped(text)
}

fn set(fields: &mut Mapping, key: &str, datum: impl Into<serde_yaml_ng::Value>) {
    // The established format also accepts nested metadata. Keep it in sync.
    let datum = datum.into();
    if let Some(nested) = fields.get_mut("metadata").and_then(|v| v.as_mapping_mut()) {
        nested.remove(key);
    }
    fields.insert(key.into(), datum);
}

fn render(
    mut fields: Mapping,
    fact: &Fact,
    source: Option<&Evidence>,
    date: &str,
) -> Result<String, &'static str> {
    if !safe_line(&fact.title, 160)
        || fact.title.contains(['[', ']'])
        || !safe_line(&fact.description, 420)
        || fact.body.trim().is_empty()
        || fact.body.len() > 8000
        || fact.body.contains('\0')
    {
        return Err("invalid memory text");
    }
    set(&mut fields, "name", fact.title.as_str());
    set(&mut fields, "description", fact.description.as_str());
    set(
        &mut fields,
        "kind",
        if fact.kind == Kind::Decision {
            "decision"
        } else {
            "lesson"
        },
    );
    set(
        &mut fields,
        "type",
        if fact.kind == Kind::Decision {
            "user"
        } else {
            "feedback"
        },
    );
    set(&mut fields, "modified", date);
    set(&mut fields, "owner_decision", fact.kind == Kind::Decision);
    if let Some(source) = source {
        set(&mut fields, "source", source.link.as_str());
        set(&mut fields, "source_at_ms", source.at);
    }
    // A rewritten assertion no longer has the old record's automatic code anchors
    // or expiry. Keep unrelated hand-written metadata.
    for key in ["anchors", "until", "check", "root", "commit"] {
        fields.remove(key);
        if let Some(nested) = fields.get_mut("metadata").and_then(|v| v.as_mapping_mut()) {
            nested.remove(key);
        }
    }
    let text = render_document(&fields, &fact.body).map_err(|_| "invalid front matter")?;
    if secret_shaped(&text) {
        return Err("key-shaped memory text");
    }
    Ok(text)
}

fn indexed_file(line: &str) -> Option<&str> {
    super::memory_format::linked_file(line).filter(|file| record_name(file))
}

/// Validate the full proposal before returning any filesystem actions.
pub fn validate(
    files: &Files,
    evidence: &[Evidence],
    changes: &[Change],
    can_tidy: bool,
    date: &str,
) -> Result<Plan, &'static str> {
    let mut plan = Plan {
        counts: Counts::default(),
        edits: BTreeMap::new(),
    };
    let mut index_rows = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut bodies: BTreeSet<String> = files
        .values()
        .filter_map(|text| parse_document(text).ok())
        .map(|doc| doc.body.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    if changes.len() > 40 {
        return Err("too many changes");
    }
    for change in changes {
        let (file, reason, fact, add) = match change {
            Change::Add { file, reason, fact } => (file, reason, Some(fact), true),
            Change::Rewrite { file, reason, fact } => (file, reason, Some(fact), false),
            Change::Delete { file, reason } => (file, reason, None, false),
        };
        if !record_name(file) || !seen.insert(file) || !safe_line(reason, 600) {
            return Err("invalid or duplicate memory path or reason");
        }
        let before = files.get(file);
        if add == before.is_some() {
            return Err("add targets an existing file or change targets an unknown file");
        }
        let prior = before.map(|text| parse_document(text)).transpose()?;
        if before.is_some_and(|text| secret_shaped(text)) {
            return Err("key-shaped text in existing target");
        }
        let pin = prior.as_ref().is_some_and(|doc| protected(&doc.fields));
        let after = if let Some(fact) = fact {
            let source = fact
                .source
                .map(|i| evidence.get(i).ok_or("unknown evidence"))
                .transpose()?;
            if !can_tidy && !add {
                return Err("tidy is not due");
            }
            if add && source.is_none() {
                return Err("addition has no session source");
            }
            if add && !bodies.insert(fact.body.split_whitespace().collect::<Vec<_>>().join(" ")) {
                return Err("addition duplicates an existing fact");
            }
            if fact.kind == Kind::Decision && !source.is_some_and(|e| e.owner) {
                return Err("owner decision has no attributable owner message");
            }
            if pin {
                let fields = &prior.as_ref().ok_or("missing previous decision")?.fields;
                let old = value(fields, "source_at_ms")
                    .and_then(|v| v.as_u64())
                    .or_else(|| {
                        let day = value(fields, "modified")?.as_str()?;
                        let date = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
                        let end = date
                            .succ_opt()?
                            .and_hms_opt(0, 0, 0)?
                            .and_utc()
                            .timestamp_millis();
                        u64::try_from(end).ok()
                    });
                if fact.kind != Kind::Decision
                    || value(fields, "name").and_then(|v| v.as_str()) != Some(fact.title.as_str())
                    || !source.zip(old).is_some_and(|(new, old)| new.at > old)
                {
                    return Err("protected memory needs a demonstrably newer owner decision");
                }
            }
            if let Some(prior) = &prior {
                let same = prior.body.trim() == fact.body.trim()
                    && value(&prior.fields, "name").and_then(|v| v.as_str())
                        == Some(fact.title.as_str())
                    && value(&prior.fields, "description").and_then(|v| v.as_str())
                        == Some(fact.description.as_str())
                    && source.is_none_or(|e| {
                        value(&prior.fields, "source").and_then(|v| v.as_str())
                            == Some(e.link.as_str())
                    });
                if same {
                    continue;
                }
            }
            let after = render(
                prior.map(|doc| doc.fields).unwrap_or_default(),
                fact,
                source,
                date,
            )?;
            let doc = parse_document(&after)?;
            index_rows.insert(file.as_str(), Some(index_line(&doc.fields, file)));
            if add {
                plan.counts.added += 1;
            } else {
                plan.counts.rewritten += 1;
            }
            Some(after)
        } else {
            if !can_tidy || pin {
                return Err("deletion is not due or targets a protected record");
            }
            plan.counts.deleted += 1;
            index_rows.insert(file.as_str(), None);
            None
        };
        plan.edits.insert(
            file.clone(),
            Edit {
                before: before.cloned(),
                after,
            },
        );
    }
    let population = files.keys().filter(|k| record_name(k)).count();
    if plan.counts.deleted > population / 5 {
        return Err("deletion exceeds one fifth of the project's records");
    }
    if !index_rows.is_empty() {
        let before = files.get(INDEX);
        let mut after = String::new();
        for line in before
            .map_or("# Memory\n", String::as_str)
            .split_inclusive('\n')
        {
            if !indexed_file(line).is_some_and(|file| index_rows.contains_key(file)) {
                after.push_str(line);
            }
        }
        for row in index_rows.values().flatten() {
            if !after.is_empty() && !after.ends_with('\n') {
                after.push('\n');
            }
            after.push_str(row);
            after.push('\n');
        }
        if after.lines().count() >= 200 || secret_shaped(&after) {
            return Err("index is too long or contains key-shaped text");
        }
        if Some(&after) != before {
            plan.edits.insert(
                INDEX.to_owned(),
                Edit {
                    before: before.cloned(),
                    after: Some(after),
                },
            );
        }
    }
    Ok(plan)
}

pub fn model_records(files: &Files, usage: &BTreeMap<String, Usage>) -> Vec<Value> {
    let mut budget: usize = 28_000;
    let mut rows = Vec::new();
    for (file, text) in files
        .iter()
        .filter(|(file, text)| record_name(file) && !secret_shaped(text))
    {
        let Ok(doc) = parse_document(text) else {
            continue;
        };
        let row = json!({
            "file":file, "protected":protected(&doc.fields),
            "description":value(&doc.fields,"description").and_then(|v| v.as_str()).map(|text| bounded(text, 220)),
            "modified":value(&doc.fields,"modified").and_then(|v| v.as_str()).map(|text| bounded(text, 40)),
            "body":bounded(&doc.body, 450), "observed_uses":usage.get(file)
        });
        let size = row.to_string().len();
        if size > budget {
            break;
        }
        budget -= size;
        rows.push(row);
    }
    rows
}

pub fn code_anchors(files: &Files) -> BTreeMap<String, Vec<super::memory_record::Bound>> {
    files
        .iter()
        .filter(|(file, text)| record_name(file) && !secret_shaped(text))
        .filter_map(|(file, text)| {
            let doc = parse_document(text).ok()?;
            let anchors = serde_yaml_ng::from_value::<Vec<super::memory_record::Bound>>(
                value(&doc.fields, "anchors")?.clone(),
            )
            .ok()?;
            Some((
                file.clone(),
                anchors
                    .into_iter()
                    .filter(|anchor| {
                        !anchor.file.is_empty()
                            && anchor.file.len() < 500
                            && !anchor.file.starts_with('/')
                            && anchor
                                .file
                                .split('/')
                                .all(|part| !matches!(part, "" | "." | ".." | ".git"))
                            && !anchor.file.chars().any(char::is_control)
                            && !secret_shaped(&anchor.file)
                    })
                    .take(10)
                    .collect(),
            ))
        })
        .collect()
}

pub fn bounded(text: &str, max_bytes: usize) -> &str {
    &text[..text.floor_char_boundary(text.len().min(max_bytes))]
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    count: u64,
    last_at: u64,
}

pub fn note_usage(usage: &mut BTreeMap<String, Usage>, files: &[String], at: u64) {
    for name in files.iter().filter(|name| record_name(name)) {
        let row = usage.entry(name.clone()).or_default();
        row.count = row.count.saturating_add(1);
        row.last_at = row.last_at.max(at);
    }
}
