//! The model a harness recorded for one of its sessions, read from where the
//! harness keeps it at the moment of the question. Read-only: a store that
//! cannot be read says nothing.
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{path::Path, time::Duration};

/// The model id (`provider/model`) that the harness of `harness:id` wrote
/// down for that session.
pub fn read(session: &str) -> Option<String> {
    read_at(&std::env::home_dir()?, session)
}

pub fn read_at(home: &Path, session: &str) -> Option<String> {
    let (harness, id) = session.split_once(':')?;
    match harness {
        // A claude.ai chat runs Claude: its harness is the name of its model family.
        "claude-web" => Some("claude-web".into()),
        "opencode" => {
            let db = open(&home.join(".local/share/opencode/opencode.db"))?;
            let raw: String = db
                .query_row("SELECT model FROM session_v2 WHERE id=?1", [id], |row| row.get(0))
                .optional()
                .ok()??;
            // The column is the `model` object of a message; the parser of messages reads it under that name.
            let model = serde_json::from_str::<serde_json::Value>(&raw).ok()?;
            crate::application::limit_history::parse::opencode_model(&serde_json::json!({ "model": model }))
        }
        "codex" => std::fs::read_dir(home)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|profile| profile.file_name().is_some_and(|name| name.as_encoded_bytes().starts_with(b".codex")))
            .find_map(|profile| {
                let db = super::codex::inventory::open_state(&profile).ok()?;
                let (provider, model): (String, String) = db
                    .query_row("SELECT model_provider,model FROM threads WHERE id=?1", [id], |row| Ok((row.get(0)?, row.get(1)?)))
                    .optional()
                    .ok()??;
                (!model.is_empty()).then(|| format!("{provider}/{model}"))
            }),
        _ => None,
    }
}

/// A store as its harness left it: opened to read only, never created.
fn open(path: &Path) -> Option<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .ok()?;
    db.busy_timeout(Duration::from_millis(250)).ok()?;
    Some(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A home with what OpenCode and Codex each keep of a session.
    #[test]
    fn reads_what_each_harness_recorded_of_a_session() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".local/share/opencode")).unwrap();
        std::fs::create_dir_all(home.path().join(".codex")).unwrap();
        Connection::open(home.path().join(".local/share/opencode/opencode.db")).unwrap()
            .execute_batch(
                "CREATE TABLE session_v2(id TEXT, model TEXT);
                 INSERT INTO session_v2 VALUES('ses_1','{\"providerID\":\"opencodex\",\"id\":\"gpt-6.3-astra\"}'),
                    ('ses_2','{\"providerID\":\"zai\",\"id\":\"glm-5.4\",\"variant\":\"max\"}');",
            )
            .unwrap();
        Connection::open(home.path().join(".codex/state_5.sqlite")).unwrap()
            .execute_batch(
                "CREATE TABLE threads(id TEXT, model_provider TEXT, model TEXT);
                 INSERT INTO threads VALUES('t1','opencodex','gpt-6.3-astra'),('t2','opencodex','');",
            )
            .unwrap();
        for (session, recorded) in [
            ("opencode:ses_1", Some("opencodex/gpt-6.3-astra")),
            ("opencode:ses_2", Some("zai/glm-5.4#max")),
            ("opencode:ses_gone", None),
            ("codex:t1", Some("opencodex/gpt-6.3-astra")),
            ("codex:t2", None),
            ("codex:t_gone", None),
            ("claude-web:session_1", Some("claude-web")),
            ("zcode:sess_1", None),
            ("nosuchstore:x", None),
        ] {
            assert_eq!(read_at(home.path(), session).as_deref(), recorded, "{session}");
        }
    }
}
