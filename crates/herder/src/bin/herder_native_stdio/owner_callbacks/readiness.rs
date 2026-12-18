//! Readiness gating for children the stall watchdog continues on its own.
//! A finished turn the watchdog will follow with «продолжай» is interim: the
//! parent hears one callback per run, when the run settles (completion report,
//! a question to a person, or the continuation limit). The watchdog records
//! that readiness under `stall-readiness`; this module turns it into the
//! same outbox row the turn scan would have written.
use super::super::{
    owner_callback_turns::ObservedTurn,
    owner_enroll::profiles,
    owner_opencode::BoundOwner,
    owner_reads::read_store,
};
use herder::{
    application::{
        claude_web_parent::{CloudCompletion, is_claude_web},
        completion::{CompletionCore, callback_message_prefix},
        completion_message::render,
        scoped_stop::ScopedAuthority,
    },
    domain::{address::SessionRef, completion::ChildCompletion},
    mcp::catalog::DeliveryPeer,
};
use serde_json::json;
use std::collections::HashSet;

// Filter before stamp selection so a quiet child is rediscovered at reset.
pub(super) use herder::application::claude_web_parent::limit_handoff::ready;

pub(super) fn cloud_message(harness: &str, name: &str, id: &str, turn: &ObservedTurn) -> String {
    let (outcome, detail) = match turn.status.as_str() {
        "failed" => (
            "failed",
            turn.failure
                .clone()
                .unwrap_or_else(|| "FAILED (failed): failed".into()),
        ),
        "stopped" => (
            "interrupted",
            turn.failure
                .clone()
                .unwrap_or_else(|| "FAILED (interrupted): interrupted".into()),
        ),
        "retrying" => (
            "retrying",
            "turn failed with capacity, herder retrying (attempt 1)".into(),
        ),
        "completed" => (
            "completed",
            match turn
                .last_assistant
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(answer) if turn.enrolled_turn != turn.turn_id => {
                    format!("finished after retry: {answer}")
                }
                Some(answer) => format!("finished: {answer}"),
                None => "completed without an assistant response".to_owned(),
            },
        ),
        "needs_input" => (
            "waiting",
            turn.last_assistant
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| "the child waits for an answer".into()),
        ),
        _ => ("unknown", turn.status.clone()),
    };
    let harness = profiles::profile(harness).label.unwrap_or(harness);
    format!("[herder callback] {harness} {name} ({id}) outcome={outcome}: {detail}")
}

/// Whether the watchdog continues this session, and how its parent is addressed.
pub(super) struct Gate {
    /// Finished turns of this session are interim until the run settles.
    pub continuation: bool,
    pub cloud: bool,
    pub parent_ref: SessionRef,
}

fn parent_reference(parent: &DeliveryPeer) -> SessionRef {
    // A claude.ai parent is addressed by its own sender. Every other parent is
    // addressed by the binding that will deliver to it.
    if is_claude_web(parent) {
        SessionRef(format!("{}:{}", profiles::WEB_HOST, parent.native_session_id))
    } else {
        SessionRef(format!(
            "callback-parent:{}:{}:{}",
            parent.harness, parent.host_id, parent.native_session_id
        ))
    }
}

pub(super) fn gate(binding: &BoundOwner, reference: &str, parent: &DeliveryPeer) -> Gate {
    Gate {
        continuation: binding
            .waits
            .auto_continues_session(&binding.harness, &binding.policy.db, reference),
        cloud: is_claude_web(parent),
        parent_ref: parent_reference(parent),
    }
}

impl Gate {
    /// The scan reports a turn unless the run swallowed it: a continued turn is
    /// interim, an enrolled callback hears only its own turn, and a turn that
    /// waits for input is not an outcome.
    pub fn admits(
        &self,
        turn: &ObservedTurn,
        completion: Option<&CloudCompletion>,
        explicit: &HashSet<(String, String)>,
        reference: &str,
    ) -> bool {
        !(self.continuation && turn.status == "completed")
            && !completion.is_some_and(|callback| {
                callback.turn_id != turn.enrolled_turn || turn.status == "needs_input"
            })
            && !(completion.is_none()
                && explicit.contains(&(reference.to_owned(), turn.enrolled_turn.clone())))
    }
}

#[derive(serde::Deserialize)]
struct ReadinessRow {
    plan: String,
    detail: String,
    #[serde(default)]
    name: Option<String>,
}

fn pending(db: herder::store::authority::Lease, reference: &str) -> Vec<(String, String)> {
    let rows = db.prepare("SELECT setting_key,value_json FROM settings WHERE scope=?1")
        .and_then(|mut statement| {
            statement.query_map(rusqlite::params![json!(["stall-readiness", reference]).to_string()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
                .map(|rows| rows.flatten().collect::<Vec<_>>())
        }).unwrap_or_default();
    // Finish the read transaction before callback_store commits on another connection.
    let observed = rows.into_iter().map(|row| {
        let recorded = super::callback_recorded_in(&db, reference, &row.0);
        (row, recorded)
    }).collect();
    drop(db);
    unrecorded(observed)
}

fn unrecorded<T>(observed: Vec<(T, bool)>) -> Vec<T> {
    observed.into_iter().filter_map(|(row, recorded)| (!recorded).then_some(row)).collect()
}

#[test]
fn readiness_omits_known_intents() {
    assert_eq!(unrecorded(vec![("sent", true), ("new", false)]), ["new"]);
}

#[test]
fn readiness_releases_snapshot_before_outbox_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let writer = rusqlite::Connection::open(&path).unwrap();
    writer.busy_timeout(std::time::Duration::ZERO).unwrap();
    writer.execute_batch(r#"PRAGMA journal_mode=DELETE; CREATE TABLE settings(scope TEXT,setting_key TEXT,value_json TEXT);
        INSERT INTO settings VALUES('["stall-readiness","child"]','turn','{}');"#).unwrap();
    let reader = rusqlite::Connection::open(&path).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let mut rows = pending(reader.into(), "child").into_iter();
    assert_eq!(rows.next().unwrap().0, "turn");
    writer.execute("INSERT INTO settings VALUES('completion-outbox-v1','event','{}')", []).unwrap();
    assert!(rows.next().is_none());
}

/// Turn the newest watchdog readiness record into one outbox row. The outbox
/// keeps one row per run, so a replayed record changes nothing.
pub(super) fn emit(
    binding: &BoundOwner,
    authority: &ScopedAuthority,
    reference: &str,
    native: &str,
    parent: &DeliveryPeer,
    gate: &Gate,
) {
    if !gate.continuation {
        return;
    }
    let Ok(db) = read_store(&binding.policy) else {
        return;
    };
    for (intent, raw) in pending(db, reference) {
        let Ok(record) = serde_json::from_str::<ReadinessRow>(&raw) else {
            continue;
        };
        let status = if record.plan == "stop" {
            "completed"
        } else {
            "needs_input"
        };
        let turn = ObservedTurn {
            turn_id: intent.clone(),
            enrolled_turn: intent.clone(),
            status: status.into(),
            title: None,
            last_assistant: Some(record.detail.clone()),
            cause: None,
            failure: None,
        };
        let name = record
            .name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("session");
        let body = if gate.cloud {
            cloud_message(&binding.harness, name, native, &turn)
        } else {
            render(reference, native, None, status, Some(&record.detail), None)
        };
        let event = ChildCompletion {
            event_id: intent.clone(),
            child: SessionRef(reference.to_owned()),
            parent: Some(gate.parent_ref.clone()),
            confirmed: true,
            parent_stopped: false,
        };
        let prefix = callback_message_prefix();
        let title = record.name;
        let _ = authority.callback_store(|writer| {
            CompletionCore::new(writer, super::now).accept_payload(
                &event,
                json!({"message": format!("{prefix}{body}"), "parent_peer": parent, "title": title}),
            )
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::local_owner::owner_callback_turns::terminal_turns;
    use herder::application::claude_web_parent::CloudCompletion;
    use super::{Gate, SessionRef, cloud_message, parent_reference};
    use herder::mcp::catalog::DeliveryPeer;

    fn turn(status: &str, answer: Option<&str>) -> super::ObservedTurn {
        super::ObservedTurn {
            turn_id: "turn".into(),
            enrolled_turn: "turn".into(),
            status: status.into(),
            title: None,
            last_assistant: answer.map(str::to_owned),
            cause: None,
            failure: None,
        }
    }

    fn peer(harness: &str, host: &str) -> DeliveryPeer {
        DeliveryPeer {
            harness: harness.into(),
            host_id: host.into(),
            native_session_id: "session_parent".into(),
        }
    }

    #[test]
    fn cloud_outcomes() {
        let thread = json_thread();
        let retries = ["b", "c", "e"].map(str::to_owned).into();
        let outcomes: Vec<_> = terminal_turns(&thread, &retries)
            .iter()
            .map(|turn| cloud_message("codex", "probe", "child", turn))
            .collect();
        assert_eq!(
            outcomes,
            [
                "[herder callback] Codex probe (child) outcome=failed: FAILED (server_overloaded): Selected model is at capacity. [redacted]",
                "[herder callback] Codex probe (child) outcome=retrying: turn failed with capacity, herder retrying (attempt 1)",
                "[herder callback] Codex probe (child) outcome=failed: FAILED (failed): another failure",
                "[herder callback] Codex probe (child) outcome=completed: finished after retry: done",
                "[herder callback] Codex probe (child) outcome=interrupted: FAILED (interrupted): interrupted",
                "[herder callback] Codex probe (child) outcome=interrupted: FAILED (aborted): aborted",
                "[herder callback] Codex probe (child) outcome=completed: completed without an assistant response",
            ]
        );
    }

    #[test]
    fn cloud_outcome_uses_the_child_harness_label() {
        let turn = super::ObservedTurn {
            turn_id: "turn".into(),
            enrolled_turn: "turn".into(),
            status: "failed".into(),
            title: None,
            last_assistant: None,
            cause: None,
            failure: Some("FAILED (unrecognized_provider): Unknown provider".into()),
        };

        assert_eq!(
            cloud_message("opencode", "session", "child", &turn),
            "[herder callback] OpenCode session (child) outcome=failed: FAILED (unrecognized_provider): Unknown provider"
        );
    }

    #[test]
    fn a_waiting_readiness_names_the_question() {
        assert_eq!(
            cloud_message("chatgpt", "probe", "child", &turn("needs_input", Some("Какой вариант: A или B?"))),
            "[herder callback] chatgpt probe (child) outcome=waiting: Какой вариант: A или B?"
        );
        assert_eq!(
            cloud_message("chatgpt", "probe", "child", &turn("needs_input", None)),
            "[herder callback] chatgpt probe (child) outcome=waiting: the child waits for an answer"
        );
    }

    #[test]
    fn gate_admits_turns_once_per_run() {
        let mut explicit = std::collections::HashSet::new();
        explicit.insert(("child".to_owned(), "enrolled".to_owned()));
        let loud = Gate {
            continuation: false,
            cloud: false,
            parent_ref: SessionRef("p".into()),
        };
        let quiet = Gate {
            continuation: true,
            cloud: false,
            parent_ref: SessionRef("p".into()),
        };
        for gate in [&loud, &quiet] {
            assert!(gate.admits(&turn("failed", None), None, &explicit, "child"));
        }
        // A continued session keeps its completed turns quiet, even the enrolled one.
        assert!(loud.admits(&turn("completed", Some("шаг")), None, &explicit, "child"));
        assert!(!quiet.admits(&turn("completed", Some("шаг")), None, &explicit, "child"));
        // An explicit enrollment still answers only its own turn.
        let completion = CloudCompletion {
            sender: peer("claude", "claude-web"),
            turn_id: "enrolled".into(),
            name: None,
            not_before_ms: None,
        };
        let enrolled = super::ObservedTurn {
            enrolled_turn: "enrolled".into(),
            ..turn("completed", Some("шаг"))
        };
        assert!(loud.admits(&enrolled, Some(&completion), &explicit, "child"));
        assert!(!loud.admits(&turn("completed", Some("later")), Some(&completion), &explicit, "child"));
        assert!(!loud.admits(&turn("needs_input", None), Some(&completion), &explicit, "child"));
        assert!(!quiet.admits(&enrolled, Some(&completion), &explicit, "child"));
    }

    #[test]
    fn parent_reference_follows_the_sender() {
        assert_eq!(
            parent_reference(&peer("claude", "claude-web")),
            SessionRef(format!("{}:session_parent", super::profiles::WEB_HOST))
        );
        assert_eq!(
            parent_reference(&peer("codex", "node")),
            SessionRef("callback-parent:codex:node:session_parent".into())
        );
    }

    fn json_thread() -> serde_json::Value {
        serde_json::json!({"turns":[
            {"id":"a","status":"inProgress","error":{"codexErrorInfo":"serverOverloaded",
             "message":"Selected model is at capacity. Bearer fixture"},"items":[
             {"type":"agentMessage","phase":"commentary","text":"stale"}]},
            {"id":"b","status":"failed","error":{"message":"another failure"}},
            {"id":"c","status":"completed","items":[{"type":"agentMessage","phase":"final_answer","text":"done"}]},
            {"id":"d","status":"interrupted"},
            {"id":"e","status":"aborted"},
            {"id":"f","status":"completed","items":[{"type":"agentMessage","phase":"commentary","text":"stale"}]}
        ]})
    }
}
