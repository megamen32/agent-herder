//! One-time import only. The runtime never reads these snapshots.
//! CI-MARK remove memory-importer size=S to=shared-files by=2027-02-01 -- delete the importer, its CLI arm and runbook after the shared-file cutover.

use super::{
    channel::{line_id, session},
    lessons::{memory_project, COMMON},
    memory_files::{self, MemoryFiles},
    memory_record::{check_memory_line, next_memory, Memory, MemoryKind, MemoryLine},
};
use serde_json::Value;
use std::{collections::BTreeMap, fs, io, path::Path};

const TOPICS: [&str; 2] = ["agent-herder", COMMON];

/// Replay the old edits, including confirmations and removals, without copying
/// the coordination journal itself. Never print source lines or parse errors.
fn replay(source: &str, force_lesson: bool) -> io::Result<Vec<Memory>> {
    let mut records = BTreeMap::new();
    for (index, raw) in source.lines().enumerate() {
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("memory") {
            continue;
        }
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid legacy record at line {}", index + 1),
            )
        };
        let mut change: MemoryLine = serde_json::from_value(value).map_err(|_| invalid())?;
        change.from = session::split(&change.from).0.to_owned();
        if change.id.is_empty() {
            change.id = line_id(raw.trim());
        }
        check_memory_line(&change).map_err(|_| invalid())?;
        if force_lesson && change.text.is_some() {
            change.kind = Some(MemoryKind::Lesson);
        }
        let id = change.id.clone();
        match next_memory(records.get(&id), change).map_err(|_| invalid())? {
            Some(memory) => {
                records.insert(id, memory);
            }
            None => {
                records.remove(&id);
            }
        }
    }
    Ok(records.into_values().collect())
}

pub fn run(channels: &Path) -> io::Result<[usize; 2]> {
    run_in(&memory_files::root()?, channels)
}

fn run_in(root: &Path, channels: &Path) -> io::Result<[usize; 2]> {
    // Read and validate both sources before touching the destination.
    let mut plans = Vec::new();
    for topic in TOPICS {
        let source = fs::read_to_string(channels.join("topics").join(format!("{topic}.jsonl")))?;
        plans.push((topic, replay(&source, topic == COMMON)?));
    }
    let mut written = [0; 2];
    for (index, (topic, memories)) in plans.into_iter().enumerate() {
        let files = MemoryFiles::new(root, memory_project(topic)).map_err(io::Error::other)?;
        written[index] = files.import(memories)?;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = r#"{"kind":"question","text":"not memory"}
{"type":"memory","from":"a","id":"one","text":"old example","anchors":[{"file":"a.rs","fragment":"before"}]}
{"type":"memory","from":"a","id":"one","anchors":[{"file":"a.rs","fragment":"after"}]}
{"type":"memory","from":"a","id":"gone","text":"temporary"}
{"type":"memory","from":"a","id":"gone","removed":true}
{"type":"memory","from":"a","id":"existing","text":"do not replace"}
"#;
    const SHARED: &str =
        r#"{"type":"memory","from":"a","id":"lesson","text":"example lesson","source":"test"}"#;

    #[test]
    fn replay_preserves_confirmed_anchor_history_and_removals() {
        let records = replay(PROJECT, false).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].id, "one");
        assert_eq!(records[1].anchors[0].fragments, ["before", "after"]);
        assert_eq!(replay(SHARED, true).unwrap()[0].kind, MemoryKind::Lesson);
    }

    #[test]
    fn migration_neither_overwrites_existing_file_nor_resurrects_a_deleted_lesson() {
        let tmp = tempfile::tempdir().unwrap();
        let channels = tmp.path().join("channels");
        let root = tmp.path().join("memory");
        fs::create_dir_all(channels.join("topics")).unwrap();
        fs::write(channels.join("topics/agent-herder.jsonl"), PROJECT).unwrap();
        fs::write(channels.join("topics/lessons.jsonl"), SHARED).unwrap();
        fs::create_dir_all(root.join("agent-herder")).unwrap();
        let existing = root.join("agent-herder/existing.md");
        fs::write(&existing, "---\nname: Existing\n---\n\nhand-written").unwrap();
        assert_eq!(run_in(&root, &channels).unwrap(), [1, 1]);
        assert!(fs::read_to_string(&existing)
            .unwrap()
            .ends_with("hand-written"));
        let common = MemoryFiles::new(&root, "common").unwrap();
        assert_eq!(common.read().unwrap().0[0].kind, MemoryKind::Lesson);
        let index = fs::read(root.join("common/MEMORY.md")).unwrap();
        assert_eq!(run_in(&root, &channels).unwrap(), [0, 0]);
        assert_eq!(index, fs::read(root.join("common/MEMORY.md")).unwrap());
        common
            .change("lesson", "2026-12-30", |_| Ok(None))
            .unwrap()
            .unwrap();
        assert_eq!(run_in(&root, &channels).unwrap(), [0, 0]);
        assert!(common.read().unwrap().0.is_empty());
    }
}
