//! OpenCode sessions: OpenChamber writes the goal into the session metadata and may keep
//! its text in `<objectives>/<session>.md`; older OpenCode versions kept a `todo` table.
use super::{Read, sqlite};
use crate::domain::unfinished::{Evidence, State, goal_state, join};
use rusqlite::Connection;
use serde_json::Value;
use std::path::Path;

pub(super) fn read(db: &Path, objectives: &Path) -> Read {
    let Some(db) = sqlite::open(db)? else {
        return Ok(vec![]);
    };
    let mut evidence = goals(&db, objectives)?;
    evidence.extend(sqlite::todos(&db)?);
    Ok(join(evidence))
}

/// The status and the text of the goal in the session metadata.
fn goal(metadata: &str) -> Option<(String, String)> {
    let metadata: Value = serde_json::from_str(metadata).ok()?;
    let goal = metadata.pointer("/openchamber/goal")?;
    let status = goal["status"].as_str()?;
    let text = goal["objective"].as_str().unwrap_or_default();
    Some((status.to_owned(), text.to_owned()))
}

/// A session id becomes a file name only when it cannot leave the folder.
fn file_name(id: &str) -> Option<String> {
    let plain = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    plain.then(|| format!("{id}.md"))
}

fn goals(db: &Connection, objectives: &Path) -> Read {
    let table = match (sqlite::has_table(db, "session_v2")?, sqlite::has_table(db, "session")?) {
        (true, _) => "session_v2",
        (false, true) => "session",
        (false, false) => return Ok(vec![]),
    };
    let mut statement = db
        .prepare(&format!(
            "SELECT id, title, directory, time_updated, metadata FROM {table}
             WHERE metadata LIKE '%\"openchamber\"%' AND parent_id IS NULL AND time_archived IS NULL"
        ))
        .map_err(sqlite::unreadable)?;
    let rows = statement
        .query_map([], |r| {
            Ok((
                Evidence {
                    id: r.get(0)?,
                    title: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    cwd: r.get(2)?,
                    moved_at_ms: r.get(3)?,
                    ..Evidence::default()
                },
                r.get::<_, String>(4)?,
            ))
        })
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        .map_err(sqlite::unreadable)?;
    Ok(rows
        .into_iter()
        .filter_map(|(evidence, metadata)| {
            let goal = goal(&metadata)?;
            // An unreadable file leaves the goal without a text; the title still names it.
            let file = objective_file(&evidence.id, &goal)
                .and_then(|name| std::fs::read_to_string(objectives.join(name)).ok());
            Some(Evidence { goal: Some(open_goal(goal, file)?), ..evidence })
        })
        .collect())
}

/// The file that has to be read for an open goal without a text of its own.
fn objective_file(id: &str, (status, text): &(String, String)) -> Option<String> {
    goal_state(status)?;
    if text.trim().is_empty() { file_name(id) } else { None }
}

/// The goal if it is still open. Its own text wins over the file.
fn open_goal((status, text): (String, String), file: Option<String>) -> Option<(String, State)> {
    let state = goal_state(&status)?;
    let text = if text.trim().is_empty() { file.unwrap_or_default() } else { text };
    Some((text, state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_goal_is_read_from_the_session_metadata() {
        for (metadata, expected) in [
            (
                r#"{"openchamber":{"goal":{"status":"blocked","objective":"ship"}}}"#,
                Some(("blocked", "ship")),
            ),
            (r#"{"openchamber":{"goal":{"status":"paused"}}}"#, Some(("paused", ""))),
            (r#"{"openchamber":{}}"#, None),
            ("not json", None),
        ] {
            let goal = goal(metadata);
            assert_eq!(goal.as_ref().map(|(s, t)| (s.as_str(), t.as_str())), expected);
        }
    }

    #[test]
    fn the_objective_file_is_only_a_fallback_of_an_open_goal() {
        let goal = |status: &str, text: &str| (status.to_owned(), text.to_owned());
        for (goal, file, wanted) in [
            (goal("blocked", "ship"), None, Some("ship")),
            (goal("blocked", " "), Some("ses_1.md"), Some("from file")),
            (goal("complete", ""), None, None),
        ] {
            assert_eq!(objective_file("ses_1", &goal).as_deref(), file, "{goal:?}");
            let open = open_goal(goal, Some("from file".into()));
            assert_eq!(open.as_ref().map(|(text, _)| text.as_str()), wanted);
        }
        let unread = open_goal(goal("blocked", ""), None);
        assert_eq!(unread, Some((String::new(), State::Blocked)));
    }

    #[test]
    fn only_a_plain_id_names_an_objective_file() {
        for (id, expected) in [
            ("ses_1a-B", Some("ses_1a-B.md")),
            ("../secret", None),
            ("a/b", None),
            ("", None),
        ] {
            assert_eq!(file_name(id).as_deref(), expected, "{id}");
        }
    }
}
