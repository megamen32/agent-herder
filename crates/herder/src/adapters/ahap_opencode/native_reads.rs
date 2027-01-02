use super::*;
impl crate::application::scoped_stop::wait_automation::NativeTurnReader for AhapOpenCode {
    fn current_turn(
        &self,
        target: &SessionAddress,
    ) -> Result<Option<crate::application::scoped_stop::wait_automation::NativeTurn>, ReadError>
    {
        self.read_current_turn(target, false)
    }

    fn recent_turns(
        &self,
        target: &SessionAddress,
        _since_ms: u64,
    ) -> Result<Vec<crate::application::scoped_stop::wait_automation::NativeTurn>, ReadError> {
        self.read_current_turn(target, self.policy.harness == "chatgpt")
            .map(|turn| turn.into_iter().collect())
    }

    fn observed_turn(
        &self,
        target: &SessionAddress,
        turn_id: &str,
    ) -> Result<Option<crate::application::scoped_stop::wait_automation::NativeTurn>, ReadError>
    {
        if !self.matches(target) || !valid_native_id(turn_id) {
            return Ok(None);
        }
        if self.policy.harness == "chatgpt" {
            return chatgpt_callback::read(self, &target.native_session_id, turn_id);
        }
        let session = self.raw_call("getSession", json!({"id":target.native_session_id}))?;
        Ok(self.with_answer(
            target,
            exact_native_turn(&session, &target.native_session_id, &self.policy.harness)
                .filter(|t| t.turn_id == turn_id),
            false,
        ))
    }
}

impl AhapOpenCode {
    fn read_current_turn(
        &self,
        target: &SessionAddress,
        background: bool,
    ) -> Result<Option<crate::application::scoped_stop::wait_automation::NativeTurn>, ReadError> {
        use crate::application::scoped_stop::wait_automation::{NativeTurnStatus, native_turn};
        if !self.matches(target) {
            return Err(ReadError("wrong instance".into()));
        }
        let session = self.raw_call("getSession", json!({"id":target.native_session_id}))?;
        if !exact_native_session(&session, &target.native_session_id, &self.policy.harness) {
            return Ok(None);
        }
        let busy = matches!(
            session.get("status").and_then(Value::as_str),
            Some("running" | "busy")
        );
        if busy && self.client.supports("getCoordinationActiveTurnId") {
            let active = self.raw_call(
                "getCoordinationActiveTurnId",
                json!({"id":target.native_session_id}),
            )?;
            return Ok(active.as_str().and_then(|id| native_turn(id, "running")));
        }
        let turn = exact_native_turn(&session, &target.native_session_id, &self.policy.harness);
        Ok(self.with_answer(target, turn.filter(|turn| {
            if busy {
                turn.status == NativeTurnStatus::Running
            } else {
                turn.status.terminal()
            }
        }), background))
    }
    /// A finished turn carries the answer it ended with, so its callback can quote it. The session
    /// row of ZCode has no assistant text (live 29.12), so the answer is read from the messages.
    fn with_answer(
        &self,
        target: &SessionAddress,
        turn: Option<crate::application::scoped_stop::wait_automation::NativeTurn>,
        background: bool,
    ) -> Option<crate::application::scoped_stop::wait_automation::NativeTurn> {
        let mut turn = turn?;
        if turn.status.terminal() && turn.last_assistant.is_none() {
            turn.last_assistant = self
                .raw_call("getSessionMessages", answer_request(&target.native_session_id, background))
                .ok()
                .and_then(|rows| turn_answer(&rows));
        }
        Some(turn)
    }
}

/// History hydration for ChatGPT callback discovery must not refresh idle time.
fn answer_request(session: &str, background: bool) -> Value {
    let mut params = json!({"id":session,"limit":50});
    if background {
        params["background"] = json!(true);
    }
    params
}

#[test]
fn callback_answer_hydration_is_background_but_an_ordinary_read_is_unchanged() {
    assert_eq!(answer_request("s", true), json!({"id":"s","limit":50,"background":true}));
    assert_eq!(answer_request("s", false), json!({"id":"s","limit":50}));
}

/// Pure: the answer that ended the last turn: the last assistant text after the last user message.
pub(super) fn turn_answer(rows: &Value) -> Option<String> {
    let rows = rows.as_array().or_else(|| rows.get("messages").and_then(Value::as_array))?;
    let start = rows.iter().rposition(|row| row["role"] == "user").map_or(0, |at| at + 1);
    rows[start..]
        .iter()
        .rev()
        .filter(|row| row["role"] == "assistant")
        .find_map(|row| row["text"].as_str().filter(|text| !text.trim().is_empty()))
        .map(str::to_owned)
}

#[test]
fn a_finished_turn_is_quoted_with_its_own_answer() {
    let user = |text: &str| json!({"role":"user","text":text});
    let assistant = |text: &str| json!({"role":"assistant","text":text});
    for (rows, expected) in [
        (json!([user("do it"), assistant("working"), assistant("DONE-zc-oc-r2")]), Some("DONE-zc-oc-r2")),
        (json!({"messages":[user("a"), assistant("first"), user("b"), assistant("second"), assistant(" ")]}), Some("second")),
        (json!([user("a"), assistant("old answer"), user("new question")]), None),
        (json!([assistant("only")]), Some("only")),
        (json!({"rows":[]}), None),
    ] {
        assert_eq!(turn_answer(&rows).as_deref(), expected, "{rows}");
    }
}
pub(super) fn exact_native_session(session: &Value, session_id: &str, harness: &str) -> bool {
    session.get("id").and_then(Value::as_str) == Some(session_id)
        && session.get("harness").and_then(Value::as_str) == Some(harness)
        && session
            .pointer("/meta/nativeSessionId")
            .and_then(Value::as_str)
            .is_none_or(|id| id == session_id)
        && session
            .pointer("/meta/nativeStateObserved")
            .and_then(Value::as_bool)
            != Some(false)
        && session
            .pointer("/meta/nativeTurnStateUnavailable")
            .and_then(Value::as_bool)
            != Some(true)
}
pub(super) fn exact_native_turn(
    session: &Value,
    session_id: &str,
    harness: &str,
) -> Option<crate::application::scoped_stop::wait_automation::NativeTurn> {
    if !exact_native_session(session, session_id, harness) {
        return None;
    }
    let projected = session.pointer("/meta/nativeLastTurn");
    let root = session.get("nativeLastTurn");
    if projected.is_some() && root.is_some() && projected != root {
        return None;
    }
    let turn = projected.or(root)?;
    crate::application::scoped_stop::wait_automation::native_turn(
        turn.get("turnId")?.as_str()?,
        turn.get("status")?.as_str()?,
    )
}

impl crate::application::scoped_stop::automation::CompletedTurnReader for AhapOpenCode {
    fn confirms_completed_turn(
        &self,
        target: &crate::domain::address::SessionAddress,
        event_id: &str,
    ) -> Result<bool, ReadError> {
        AhapOpenCode::confirms_completed_turn(self, target, event_id)
    }
}
pub(super) fn exact_completed_turn(session: &Value, session_id: &str, harness: &str, event_id: &str) -> bool {
    if session.get("id").and_then(Value::as_str) != Some(session_id)
        || session.get("harness").and_then(Value::as_str) != Some(harness)
        || session
            .pointer("/meta/nativeStateObserved")
            .and_then(Value::as_bool)
            == Some(false)
        || session
            .pointer("/meta/nativeTurnStateUnavailable")
            .and_then(Value::as_bool)
            == Some(true)
    {
        return false;
    }
    let turn = session
        .pointer("/meta/nativeLastTurn")
        .or_else(|| session.get("nativeLastTurn"));
    turn.is_some_and(|turn| {
        turn.get("turnId").and_then(Value::as_str) == Some(event_id)
            && turn.get("status").and_then(Value::as_str) == Some("completed")
    })
}
pub(super) fn valid_native_id(v: &str) -> bool {
    !v.is_empty() && v.len() <= 4096 && !v.chars().any(char::is_control)
}

/// Only the verified native synthetic projection can confirm automatic input.
pub(crate) fn is_opencode_synthetic_input(row: &Value, session: &str) -> bool {
    if row.get("role").and_then(Value::as_str) != Some("system")
        || row.get("nativeInputType").and_then(Value::as_str) != Some("synthetic")
        || row.get("sessionId").and_then(Value::as_str) != Some(session)
    {
        return false;
    }
    let Some(key) = row
        .get("inputId")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
    else {
        return false;
    };
    let binding = serde_json::to_vec(&("herder-opencode-synthetic-queue-v1", session, key))
        .expect("string binding");
    let digest = Sha256::digest(binding)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let expected = format!("msg_herderauto{digest}");
    row.get("id").and_then(Value::as_str) == Some(expected.as_str())
        && row.get("nativeMessageId").and_then(Value::as_str) == Some(expected.as_str())
}
