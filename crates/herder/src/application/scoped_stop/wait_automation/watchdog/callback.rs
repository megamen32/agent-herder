//! What the parent notifier and the watchdog share about a session that
//! continues on its own: whether it does, which input is final, and where a
//! claude.ai parent's callback enrollment moves when «продолжай» is sent.
use crate::application::claude_web_parent::{CloudCompletion, is_claude_web};
use crate::domain::auto_continue::{Mode, callback::Gate};
use rusqlite::{Connection, OptionalExtension};
use serde_json::json;

use super::targets::{Targets, parse_targets};

/// Whether the watchdog of this process continues `session` on its own. The
/// notifier runs in the same process, so it reads the same configuration:
/// `stall` is `AGENT_HERDER_STALL_WATCHDOG`, `mode` is
/// `AGENT_HERDER_CHATGPT_AUTO_CONTINUE`. A child the notifier tracks always
/// has a parent, which is what the default mode asks for.
pub fn continues(stall: Option<&str>, mode: Option<&str>, single_turn: bool, session: &str) -> bool {
    single_turn
        && Mode::parse(mode) != Mode::Off
        && match stall.and_then(parse_targets) {
            Some(Targets::Auto) => true,
            Some(Targets::Explicit(targets)) => targets.iter().any(|t| t.session_ref == session),
            None => false,
        }
}

/// Read the newest input of `session` and the input the watchdog settled.
pub fn gate(
    c: &Connection,
    principal: &str,
    instance_id: &str,
    session: &str,
    applies: bool,
) -> Result<Gate, &'static str> {
    if !applies {
        return Ok(Gate::default());
    }
    let latest = crate::application::scoped_stop::mcp_stop::latest_input(c, session)
        .map_err(|_| "store_unavailable")?
        .map(|input| input.0);
    let raw: Option<String> = c
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params![json!(["stall", principal, instance_id]).to_string(), session],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| "store_unavailable")?;
    let auto = raw
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|state| serde_json::from_value::<crate::domain::auto_continue::History>(state["auto"].clone()).ok())
        .unwrap_or_default();
    Ok(Gate {
        applies,
        latest,
        settled: auto.settled,
        note: auto.note,
    })
}

fn scope(session: &str) -> String {
    json!(["cloud-completion", session]).to_string()
}

/// The ids a delivered input is known by: its native receipt id, as delivery
/// enrolls it, and the native message id it names, as a manual registration
/// does. `alias` maps the first to the second.
pub(super) fn input_ids(
    c: &Connection,
    intent: &str,
    alias: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<String>, &'static str> {
    let native: Option<String> = c
        .query_row(
            "SELECT json_extract(native_receipt,'$.native_id') FROM intents
             WHERE intent_id=?1 AND json_valid(native_receipt)",
            [intent],
            |r| r.get(0),
        )
        .optional()
        .map(Option::flatten)
        .map_err(|_| "store_unavailable")?;
    Ok(ids(native, alias))
}

/// Pure part of `input_ids`: the receipt id, then its distinct message id.
pub(super) fn ids(native: Option<String>, alias: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut ids: Vec<String> = native.into_iter().collect();
    if let Some(message) = ids.first().and_then(|id| alias(id))
        && !ids.contains(&message)
    {
        ids.push(message);
    }
    ids
}

/// The enrollment key of the first id a claude.ai parent enrolled for.
fn enrolled_key(c: &Connection, session: &str, ids: &[String]) -> Result<Option<String>, &'static str> {
    for id in ids {
        let found: bool = c
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM settings WHERE scope=?1 AND setting_key=?2)",
                rusqlite::params![scope(session), id],
                |r| r.get(0),
            )
            .map_err(|_| "store_unavailable")?;
        if found {
            return Ok(Some(id.clone()));
        }
    }
    Ok(None)
}

/// A claude.ai parent waits for the answer to this very input.
pub(super) fn enrolled_for(c: &Connection, session: &str, ids: &[String]) -> Result<bool, &'static str> {
    enrolled_key(c, session, ids).map(|key| key.is_some())
}

/// The stored state of the parent callback for this input's turn, if any.
pub(super) fn parent_state(c: &Connection, session: &str, ids: &[String]) -> Option<String> {
    ids.iter().find_map(|id| {
        crate::application::completion::outbox_status(
            c,
            &crate::application::completion::outbox_key(session, id),
        )
        .and_then(|status| status["state"].as_str().map(str::to_owned))
    })
}

/// The enrollment that now waits for the continuation's own turn. Only a
/// claude.ai sender is carried; anything else is left where it was.
pub(super) fn carried(enrolled: CloudCompletion, turn_id: &str) -> Option<CloudCompletion> {
    (is_claude_web(&enrolled.sender) && !turn_id.is_empty() && turn_id.len() <= 512).then(|| {
        CloudCompletion {
            turn_id: turn_id.into(),
            ..enrolled
        }
    })
}

/// The answer a claude.ai parent waits for now follows the continuation. The
/// input it enrolled for, known by the ids `from`, is followed by «продолжай» and can no longer
/// finish, so that one enrollment moves to the continuation. Enrollments for
/// other inputs, of the same chat or another, stay where they are.
pub(super) fn carry_enrollments(
    c: &Connection,
    session: &str,
    from: &[String],
    turn_id: &str,
    now: u64,
) -> Result<(), &'static str> {
    let Some(from) = enrolled_key(c, session, from)? else {
        return Ok(());
    };
    let scope = scope(session);
    let raw: Option<String> = c
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params![scope, from],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| "store_unavailable")?;
    let Some(item) = raw
        .and_then(|raw| serde_json::from_str::<CloudCompletion>(&raw).ok())
        .and_then(|item| carried(item, turn_id))
    else {
        return Ok(());
    };
    let value = serde_json::to_string(&item).map_err(|_| "store_unavailable")?;
    let tx = c.unchecked_transaction().map_err(|_| "store_unavailable")?;
    // A chat already enrolled for the continuation keeps its row, and then the
    // carried one stays on its input too, so no recipient is lost.
    let inserted = tx
        .execute(
            "INSERT OR IGNORE INTO settings(scope,setting_key,value_json,revision,updated_at)
             VALUES(?1,?2,?3,1,?4)",
            rusqlite::params![scope, turn_id, value, now.to_string()],
        )
        .map_err(|_| "store_unavailable")?;
    if inserted == 1 {
        tx.execute(
            "DELETE FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params![scope, from],
        )
        .map_err(|_| "store_unavailable")?;
    }
    tx.commit().map_err(|_| "store_unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::catalog::DeliveryPeer;

    #[test]
    fn continues_table() {
        for (stall, mode, single, expected) in [
            (Some("auto"), None, true, true),
            (Some("auto"), Some("all"), true, true),
            (Some("auto"), Some("off"), true, false),
            (Some("auto"), None, false, false),
            (None, None, true, false),
            (Some("bogus"), None, true, false),
            (Some(r#"[{"session_ref":"s"}]"#), None, true, true),
            (Some(r#"[{"session_ref":"other"}]"#), None, true, false),
            (Some("[]"), None, true, false),
        ] {
            assert_eq!(continues(stall, mode, single, "s"), expected, "{stall:?} {mode:?} {single}");
        }
    }

    fn item(host: &str, session: &str, turn: &str) -> CloudCompletion {
        CloudCompletion {
            sender: DeliveryPeer {
                host_id: host.into(),
                harness: "claude".into(),
                native_session_id: session.into(),
            },
            turn_id: turn.into(),
            name: Some(turn.into()),
        }
    }

    #[test]
    fn ids_add_a_distinct_message_id() {
        let alias = |id: &str| (id == "receipt").then(|| "message".to_string());
        assert_eq!(ids(Some("receipt".into()), &alias), ["receipt", "message"]);
        assert_eq!(ids(Some("other".into()), &alias), ["other"]);
        let same = |id: &str| Some(id.to_string());
        assert_eq!(ids(Some("x".into()), &same), ["x"]);
        assert!(ids(None, &alias).is_empty());
    }

    #[test]
    fn carried_moves_a_web_enrollment_only() {
        let moved = carried(item("claude-web", "session_a", "t1"), "next").unwrap();
        assert_eq!((moved.turn_id.as_str(), moved.name.as_deref()), ("next", Some("t1")));
        assert_eq!(moved.sender.native_session_id, "session_a");
        assert!(carried(item("node", "session_a", "t1"), "next").is_none());
        assert!(carried(item("claude-web", "session_a", "t1"), "").is_none());
        assert!(carried(item("claude-web", "session_a", "t1"), &"x".repeat(513)).is_none());
    }
}
