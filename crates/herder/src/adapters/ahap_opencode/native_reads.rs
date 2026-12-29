use super::*;
#[cfg(any(target_os = "linux", target_os = "macos"))]
impl crate::application::scoped_stop::wait_automation::NativeTurnReader for AhapOpenCode {
    fn current_turn(
        &self,
        target: &SessionAddress,
    ) -> Result<Option<crate::application::scoped_stop::wait_automation::NativeTurn>, ReadError>
    {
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
        Ok(turn.filter(|turn| {
            if busy {
                turn.status == NativeTurnStatus::Running
            } else {
                turn.status.terminal()
            }
        }))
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
        Ok(
            exact_native_turn(&session, &target.native_session_id, &self.policy.harness)
                .filter(|t| t.turn_id == turn_id),
        )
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
#[cfg(any(target_os = "linux", target_os = "macos"))]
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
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
