//! Project authoritative native turns. A receipt for turn/start proves only admission.
use super::owner_opencode::BoundOwner;
use herder::{
    application::scoped_stop::watchlist::excerpt,
    domain::address::{SessionAddress, SessionRef},
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Clone)]
pub(super) struct ObservedTurn {
    pub turn_id: String,
    pub enrolled_turn: String,
    pub status: String,
    pub title: Option<String>,
    pub last_assistant: Option<String>,
    pub cause: Option<String>,
    pub failure: Option<String>,
}

pub(super) struct CallbackObservation {
    pub turns: Vec<ObservedTurn>,
    pub index_enrichment: super::owner_reads::IndexEnrichment,
    /// The newest turn has not ended yet, as far as this read could see.
    pub open: bool,
    pub running: bool,
}

/// How far back an earlier turn that ended is still reported: a restart, which
/// forgets what it has read, must not replay a child's old turns.
pub(super) const RECENT_TURNS_MS: u64 = 30 * 60_000;

/// Pure: the read saw no ended newest turn. A running turn, or nothing at all
/// right after an end-of-turn event (the store lags the event by a moment).
pub(super) fn newest_open(turns: &[herder::application::scoped_stop::NativeTurn]) -> bool {
    turns.last().is_none_or(|turn| !turn.status.terminal())
}

/// Unlike `newest_open`, an empty read is not proof of running work.
fn newest_running(turns: &[herder::application::scoped_stop::NativeTurn]) -> bool {
    use herder::application::scoped_stop::NativeTurnStatus;
    turns.last().is_some_and(|turn| matches!(turn.status, NativeTurnStatus::Running))
}

fn observed_native_turn(
    turn: herder::application::scoped_stop::NativeTurn,
) -> Option<ObservedTurn> {
    use herder::application::scoped_stop::wait_automation::NativeTurnStatus;
    let status = match turn.status {
        NativeTurnStatus::Completed => "completed",
        NativeTurnStatus::Failed => "failed",
        NativeTurnStatus::Interrupted | NativeTurnStatus::Cancelled => "stopped",
        NativeTurnStatus::Running => return None,
    };
    Some(ObservedTurn {
        enrolled_turn: turn.turn_id.clone(),
        turn_id: turn.turn_id,
        status: status.into(),
        title: None,
        last_assistant: turn.last_assistant.map(|text| excerpt(&text, 600)),
        cause: None,
        failure: turn.failure,
    })
}

impl BoundOwner {
    /// Whether the process that owns the child's turn still runs it. Another
    /// app-server process reads a running turn from its rollout as interrupted,
    /// so only the owner can say that nothing terminal happened yet.
    pub(super) fn callback_running(&self, target: &SessionAddress) -> bool {
        self.callback_control
            .as_ref()
            .and_then(|control| {
                herder::application::read_census::record_internal(herder::application::read_census::InternalOrigin::CallbackRunning);
                control.control.read_snapshot_thread(target).ok()
            })
            .is_some_and(|thread| thread["status"]["type"].as_str() == Some("active"))
    }

    /// One index query for the whole group: the last write time of each child.
    pub(super) fn callback_stamps(&self, children: &[String]) -> HashMap<String, i64> {
        let Some(control) = &self.callback_control else {
            return HashMap::new();
        };
        herder::adapters::codex::inventory::revision_stamps(control.control.code_home(), children)
            .unwrap_or_default()
    }

    /// Terminal turns of the child. A native thread can end a turn without
    /// changing its own `updatedAt`, so the caller decides by the index stamp.
    pub(super) fn callback_turns(
        &self,
        target: &SessionAddress,
        session: &SessionRef,
        enrolled_turn: Option<&str>,
    ) -> Result<CallbackObservation, &'static str> {
        let Some(control) = &self.callback_control else {
            let since = super::owner_callbacks::now().saturating_sub(RECENT_TURNS_MS);
            let turns = self
                .source
                .callback_turn(&self.identity, session, enrolled_turn, since)?;
            return Ok(CallbackObservation {
                open: newest_open(&turns),
                running: newest_running(&turns),
                turns: turns.into_iter().filter_map(observed_native_turn).collect(),
                index_enrichment: super::owner_reads::IndexEnrichment::Unavailable,
            });
        };
        if target.instance != self.instance {
            return Err("child_instance_mismatch");
        }
        let index_revision = super::owner_reads::observation_revision(
            &self.identity, &self.policy, session,
        ).ok();
        let thread = {
            let mut reader = control.reader.try_lock().map_err(|_| "observation_busy")?;
            herder::application::read_census::record_internal(herder::application::read_census::InternalOrigin::CallbackHistory);
            reader.read_thread_with_turns(&target.native_session_id).map_err(|_| "terminal_events_unavailable")?
        };
        let index_enrichment = super::owner_reads::observe_codex_turns(
            &self.identity, &self.policy, session, &thread, index_revision.as_ref(),
        );
        let retries = (|| -> Option<HashSet<String>> {
            let db = super::owner_reads::read_store(&self.policy).ok()?;
            let mut query = db
                .prepare(
                    "SELECT json_extract(native_receipt, '$.native_id') FROM intents
                 WHERE principal=?1 AND target=?2 AND request_key GLOB 'codex-recovery:*'
                   AND state IN ('admitted','confirmed') AND json_valid(native_receipt)
                   AND json_extract(native_receipt, '$.request_key')=request_key",
                )
                .ok()?;
            query
                .query_map(
                    rusqlite::params![self.policy.principal.0, session.0],
                    |row| row.get::<_, String>(0),
                )
                .ok()?
                .collect::<Result<_, _>>()
                .ok()
        })()
        .unwrap_or_default();
        Ok(CallbackObservation {
            turns: terminal_turns(&thread, &retries),
            index_enrichment,
            open: false,
            running: false,
        })
    }
}

pub(super) fn terminal_turns(thread: &Value, retries: &HashSet<String>) -> Vec<ObservedTurn> {
    let title = thread["name"]
        .as_str()
        .or_else(|| thread["preview"].as_str())
        .map(|s| excerpt(s, 96));
    let Some(turns) = thread["turns"].as_array() else {
        return Vec::new();
    };
    let waiting = thread["status"]["activeFlags"]
        .as_array()
        .is_some_and(|flags| {
            flags
                .iter()
                .any(|f| matches!(f.as_str(), Some("waitingOnApproval" | "waitingOnUserInput")))
        });
    let mut events = Vec::new();
    let mut capacity_notices = HashSet::new();
    let mut failed_root = None;
    for (index, turn) in turns.iter().enumerate() {
        let preceding_failure = failed_root.take();
        let Some(id) = turn["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let retry = preceding_failure.filter(|_| retries.contains(id));
        let root = retry.map_or(id, |(root, _)| root);
        if matches!(retry, Some((_, true))) && capacity_notices.insert(root) {
            events.push(ObservedTurn {
                turn_id: format!("retry:{root}"),
                enrolled_turn: root.into(),
                status: "retrying".into(),
                title: title.clone(),
                last_assistant: None,
                cause: None,
                failure: None,
            });
        }
        let status = match turn["status"].as_str() {
            _ if !turn["error"].is_null() => "failed",
            Some("completed") => "completed",
            Some("failed") => "failed",
            Some("interrupted" | "stopped" | "aborted" | "cancelled") => "stopped",
            Some("needsInput" | "needs_input") => "needs_input",
            Some("inProgress") if waiting && index + 1 == turns.len() => "needs_input",
            _ => continue,
        };
        let assistant = turn["items"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .rev()
                    .find(|item| item["type"] == "agentMessage")
                    .filter(|item| {
                        item["phase"]
                            .as_str()
                            .is_none_or(|phase| phase == "final_answer")
                            && item["delivery"] != "async"
                    })
            })
            .and_then(|item| item["text"].as_str());
        let mut cause = None;
        let mut failure = None;
        if matches!(status, "failed" | "stopped") {
            let details = herder::application::provider_failure::describe(&turn["error"]);
            cause = details["cause"].as_str().map(str::to_owned);
            let capacity = cause.as_deref() == Some("model_capacity");
            failed_root = Some((root, capacity));
            let fallback = if status == "stopped" {
                turn["status"].as_str().unwrap_or("interrupted")
            } else {
                "failed"
            };
            let code = if capacity {
                "server_overloaded"
            } else {
                details["class"].as_str().unwrap_or(fallback)
            };
            let message = details["message"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback);
            failure = Some(format!("FAILED ({code}): {message}"));
        }
        events.push(ObservedTurn {
            enrolled_turn: root.into(),
            turn_id: id.into(),
            status: status.into(),
            title: title.clone(),
            last_assistant: assistant.map(|s| excerpt(s, 600)),
            cause,
            failure,
        });
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn newest_open_uses_the_last_turn_and_handles_all_terminal_statuses() {
        use herder::application::scoped_stop::{NativeTurn, NativeTurnStatus};
        let turn = |status| NativeTurn {
            turn_id: "turn".into(),
            status,
            last_assistant: None,
            failure: None,
        };
        assert!(newest_open(&[]));
        assert!(!newest_running(&[]));
        assert!(newest_running(&[turn(NativeTurnStatus::Running)]));
        assert!(!newest_running(&[turn(NativeTurnStatus::Running), turn(NativeTurnStatus::Completed)]));
        assert!(newest_open(&[turn(NativeTurnStatus::Completed), turn(NativeTurnStatus::Running)]));
        for status in [
            NativeTurnStatus::Completed,
            NativeTurnStatus::Failed,
            NativeTurnStatus::Interrupted,
            NativeTurnStatus::Cancelled,
        ] {
            assert!(!newest_open(&[turn(NativeTurnStatus::Completed), turn(status)]));
        }
    }

    #[test]
    fn native_opencode_answer_reaches_the_observed_turn() {
        use herder::application::scoped_stop::{NativeTurn, NativeTurnStatus};
        let answer = "x".repeat(700);
        let observed = observed_native_turn(NativeTurn {
            turn_id: "user-message".into(),
            status: NativeTurnStatus::Completed,
            last_assistant: Some(answer),
            failure: None,
        })
        .unwrap();
        assert!(observed.last_assistant.as_ref().unwrap().chars().count() <= 600);
        assert!(observed.last_assistant.as_ref().unwrap().ends_with('…'));
    }

    #[test]
    fn cloud_retry_chain_keeps_one_notice_and_the_enrolled_success() {
        let retries = HashSet::from(["retry1".to_owned(), "retry2".to_owned()]);
        let events = terminal_turns(
            &json!({"turns":[
            {"id":"original","status":"failed","error":{"codexErrorInfo":"serverOverloaded"}},
            {"id":"retry1","status":"failed"},
            {"id":"retry2","status":"completed","items":[{"type":"agentMessage","text":"answer"}]},
            {"id":"manual","status":"completed"}]}),
            &retries,
        );
        let outcomes: Vec<_> = events
            .iter()
            .map(|t| (t.enrolled_turn.as_str(), t.status.as_str()))
            .collect();
        assert_eq!(
            outcomes,
            [
                ("original", "failed"),
                ("original", "retrying"),
                ("original", "failed"),
                ("original", "completed"),
                ("manual", "completed")
            ]
        );
        assert_eq!(events[0].cause.as_deref(), Some("model_capacity"));
        assert_eq!(events[3].last_assistant.as_deref(), Some("answer"));
    }

    #[test]
    fn native_wait_flags_apply_only_to_the_current_turn() {
        for flag in ["waitingOnApproval", "waitingOnUserInput"] {
            let events = terminal_turns(
                &json!({"status":{"type":"active","activeFlags":[flag]},"turns":[
                {"id":"older","status":"inProgress"},{"id":"current","status":"inProgress"}]}),
                &HashSet::new(),
            );
            assert_eq!(events.len(), 1);
            assert_eq!(
                (&*events[0].turn_id, &*events[0].status),
                ("current", "needs_input")
            );
        }
    }
    #[test]
    fn terminal_events_keep_each_turn_and_its_own_result() {
        let events = terminal_turns(
            &json!({"name":"child","turns":[
            {"id":"a","status":"completed","items":[{"type":"agentMessage","text":"done"}]},
            {"id":"b","status":"failed","error":{"message":"503 Service Unavailable: gpt-6.1-terra model unavailable"}},
            {"id":"c","status":"needsInput"},{"id":"d","status":"inProgress"}]}),
            &HashSet::new(),
        );
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].last_assistant.as_deref(), Some("done"));
        assert_eq!(events[1].cause.as_deref(), Some("model_unavailable"));
        assert_eq!(events[2].status, "needs_input");
        assert!(events[2].last_assistant.is_none());
    }
}
