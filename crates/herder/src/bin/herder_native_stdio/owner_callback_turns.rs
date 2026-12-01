//! Project authoritative native turns. A receipt for turn/start proves only admission.
use super::owner_opencode::BoundOwner;
use herder::{
    application::scoped_stop::watchlist::excerpt,
    domain::address::{SessionAddress, SessionRef},
};
use serde_json::Value;

pub(super) struct ObservedTurn {
    pub turn_id: String,
    pub status: String,
    pub title: Option<String>,
    pub last_assistant: Option<String>,
    pub cause: Option<String>,
}

impl BoundOwner {
    pub(super) fn callback_turns(
        &self,
        target: &SessionAddress,
        session: &SessionRef,
    ) -> Result<Vec<ObservedTurn>, &'static str> {
        let Some(control) = &self.callback_control else {
            use herder::application::scoped_stop::wait_automation::NativeTurnStatus;
            let Some(turn) = self.source.callback_turn(&self.identity, session)? else {
                return Ok(Vec::new());
            };
            let status = match turn.status {
                NativeTurnStatus::Completed => "completed",
                NativeTurnStatus::Failed => "failed",
                NativeTurnStatus::Interrupted | NativeTurnStatus::Cancelled => "stopped",
                NativeTurnStatus::Running => return Ok(Vec::new()),
            };
            return Ok(vec![ObservedTurn {
                turn_id: turn.turn_id,
                status: status.into(),
                title: None,
                last_assistant: None,
                cause: None,
            }]);
        };
        if target.instance != self.instance {
            return Err("child_instance_mismatch");
        }
        let thread = control
            .reader
            .try_lock()
            .map_err(|_| "observation_busy")?
            .read_thread_with_turns(&target.native_session_id)
            .map_err(|_| "terminal_events_unavailable")?;
        Ok(terminal_turns(&thread))
    }
}

fn terminal_turns(thread: &Value) -> Vec<ObservedTurn> {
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
    for (index, turn) in turns.iter().enumerate() {
        let Some(id) = turn["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let status = match turn["status"].as_str() {
            Some("completed") if !turn["error"].is_null() => "failed",
            Some("completed") => "completed",
            Some("failed") => "failed",
            Some("interrupted" | "stopped") => "stopped",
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
            })
            .and_then(|item| item["text"].as_str());
        let cause = (status == "failed")
            .then(|| herder::application::provider_failure::describe(&turn["error"]))
            .and_then(|failure| failure["cause"].as_str().map(str::to_owned));
        events.push(ObservedTurn {
            turn_id: id.into(),
            status: status.into(),
            title: title.clone(),
            last_assistant: assistant.map(|s| excerpt(s, 600)),
            cause,
        });
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_wait_flags_apply_only_to_the_current_turn() {
        for flag in ["waitingOnApproval", "waitingOnUserInput"] {
            let events = terminal_turns(
                &json!({"status":{"type":"active","activeFlags":[flag]},"turns":[
                {"id":"older","status":"inProgress"},{"id":"current","status":"inProgress"}]}),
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
        let events = terminal_turns(&json!({"name":"child","turns":[
            {"id":"a","status":"completed","items":[{"type":"agentMessage","text":"done"}]},
            {"id":"b","status":"failed","error":{"message":"503 Service Unavailable: gpt-6.1-terra model unavailable"}},
            {"id":"c","status":"needsInput"},{"id":"d","status":"inProgress"}]}));
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].last_assistant.as_deref(), Some("done"));
        assert_eq!(events[1].cause.as_deref(), Some("model_unavailable"));
        assert_eq!(events[2].status, "needs_input");
        assert!(events[2].last_assistant.is_none());
    }
}
