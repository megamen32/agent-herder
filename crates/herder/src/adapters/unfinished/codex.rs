//! Codex keeps goals in `goals_<n>.sqlite` and threads in `state_<n>.sqlite`.
use super::{Read, sqlite};
use crate::domain::unfinished::{Evidence, clip, goal_state};
use std::path::{Path, PathBuf};

const TITLE_CHARS: usize = 80;

pub(super) fn read(home: &Path) -> Read {
    let names = match std::fs::read_dir(home) {
        Ok(entries) => entries
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .collect::<Vec<_>>(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(_) => return Err(sqlite::UNREADABLE),
    };
    let store = |prefix| latest(&names, prefix).map(|name| home.join(name));
    match (store("goals_"), store("state_")) {
        (Some(goals), Some(threads)) => read_goals(&goals, &threads),
        _ => Ok(vec![]),
    }
}

/// Codex raises the number in the file name when it changes the schema.
fn latest(names: &[String], prefix: &str) -> Option<String> {
    names
        .iter()
        .filter_map(|name| {
            let number = name.strip_prefix(prefix)?.strip_suffix(".sqlite")?;
            Some((number.parse::<u32>().ok()?, name))
        })
        .max()
        .map(|(_, name)| name.clone())
}

/// Reads two stores and joins them here: one read-only connection each.
fn read_goals(goals: &PathBuf, threads: &PathBuf) -> Read {
    let (Some(goals), Some(threads)) = (sqlite::open(goals)?, sqlite::open(threads)?) else {
        return Ok(vec![]);
    };
    let mut statement = goals
        .prepare("SELECT thread_id, objective, status, updated_at_ms FROM thread_goals")
        .map_err(sqlite::unreadable)?;
    let open = statement
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        .map_err(sqlite::unreadable)?;
    let mut thread = threads
        .prepare(
            "SELECT cwd, title, coalesce(updated_at_ms, updated_at * 1000) FROM threads
             WHERE id = ?1 AND archived = 0 AND coalesce(thread_source, 'user') <> 'subagent'",
        )
        .map_err(sqlite::unreadable)?;
    let mut evidence = Vec::new();
    for (id, objective, status, updated) in open {
        let Some(state) = goal_state(&status) else {
            continue;
        };
        // No thread row: the thread is archived, deleted, or belongs to a subagent.
        let mut rows = thread.query([&id]).map_err(sqlite::unreadable)?;
        let Some(row) = rows.next().map_err(sqlite::unreadable)? else {
            continue;
        };
        let moved: i64 = row.get(2).map_err(sqlite::unreadable)?;
        evidence.push(Evidence {
            title: clip(&row.get::<_, String>(1).map_err(sqlite::unreadable)?, TITLE_CHARS),
            cwd: row.get(0).map_err(sqlite::unreadable)?,
            moved_at_ms: moved.max(updated),
            goal: Some((objective, state)),
            todos: vec![],
            id,
        });
    }
    Ok(evidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_store_with_the_highest_number_is_current() {
        let names: Vec<String> = ["state_5.sqlite", "state_12.sqlite", "state_12.sqlite-wal", "goals_1.sqlite"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(latest(&names, "state_").as_deref(), Some("state_12.sqlite"));
        assert_eq!(latest(&names, "goals_").as_deref(), Some("goals_1.sqlite"));
        assert_eq!(latest(&names, "memories_"), None);
    }
}
