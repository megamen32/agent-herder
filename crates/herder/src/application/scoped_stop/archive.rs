//! Archive through the existing native adapter; durable keys share the authority store.
use super::{GateError, ScopedAuthority, scope_held, scope_identity_valid};
use crate::{
    application::reconcile::ReceiptBinding,
    auth::identity::{Caller, ConnectionIdentity, Grant},
    domain::address::{InstanceRef, SessionRef},
    store::intents::{NewIntent, PrepareResult},
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// What the adapter's answer proves: the stored state and the caller's result.
/// A failure keeps the harness's own words, also where its effect stays unknown.
fn archive_outcome(
    receipt: Result<Value, ()>,
    session: &str,
    native_id: &str,
    archived: bool,
) -> (&'static str, Value) {
    let receipt = receipt.unwrap_or(Value::Null);
    if receipt["sessionId"] == native_id && receipt["ok"] == true {
        let mut value = json!({"session_ref":session,"archived":archived,"effect":"confirmed"});
        // A registry-level archive names where the row went.
        if let Some(reason) = receipt.get("reason") {
            value["reason"] = reason.clone();
        }
        if let Some(background) = receipt.get("background_commands") {
            value["background_commands"] = background.clone();
        }
        return ("confirmed", value);
    }
    let failed = receipt["ok"] == false;
    let (state, code, effect) = if failed && receipt["effect"] == "none" {
        ("rejected", "archive_refused", "none")
    } else {
        ("unknown", "archive_outcome_unknown", "unknown")
    };
    let mut value = json!({"session_ref":session,"code":code,"effect":effect});
    if let Some(reason) = receipt["reason"].as_str().filter(|_| failed) {
        value["reason"] = reason.into();
    }
    (state, value)
}

/// Pure: does a person's stop refuse this change? Archiving starts no work, so
/// a stopped session can be put away (live 29.12: stopped test sessions could
/// not be cleaned up); the stop itself stays and still holds off automatic
/// continuing. An adapter may explicitly declare a restore that only changes
/// visibility, not sends, wakeups or the hold itself.
fn stop_refuses(held: bool, archived: bool, restore_is_only_visibility: bool) -> bool {
    held && !archived && !restore_is_only_visibility
}

impl ScopedAuthority {
    /// Native callback is bounded and must never retry. The authority gate covers
    /// identity/STOP validation, dispatch and receipt persistence, as for send.
    pub fn archive_session(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        request_key: &str,
        native: impl FnOnce(&str) -> Result<Value, ()>,
    ) -> Result<Value, GateError> {
        self.set_archived(
            identity,
            grants,
            session,
            instance,
            request_key,
            true,
            native,
        )
    }

    pub fn set_archived(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        request_key: &str,
        archived: bool,
        native: impl FnOnce(&str) -> Result<Value, ()>,
    ) -> Result<Value, GateError> {
        self.set_archived_with(
            identity,
            grants,
            session,
            instance,
            request_key,
            archived,
            |_, id| native(id),
        )
    }

    /// The caller attests that restoring visibility admits no work and leaves
    /// the automation hold intact.
    pub fn set_session_visibility(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        request_key: &str,
        archived: bool,
        native: impl FnOnce(&str) -> Result<Value, ()>,
    ) -> Result<Value, GateError> {
        self.set_archived_inner(identity, grants, session, instance, request_key, archived, true,
            |_, id| native(id))
    }

    /// `effect` runs once under the authority gate with its open writer: either
    /// the adapter's native call or a reversible write into the herder registry.
    pub fn set_archived_with(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        request_key: &str,
        archived: bool,
        effect: impl FnOnce(&mut crate::store::Writer, &str) -> Result<Value, ()>,
    ) -> Result<Value, GateError> {
        if request_key.is_empty()
            || request_key.len() > 4096
            || request_key.chars().any(char::is_control)
        {
            return Ok(json!({"code":"invalid_request","effect":"none"}));
        }
        self.set_archived_inner(identity, grants, session, instance, request_key, archived, false, effect)
    }

    fn set_archived_inner(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        request_key: &str,
        archived: bool,
        restore_is_only_visibility: bool,
        effect: impl FnOnce(&mut crate::store::Writer, &str) -> Result<Value, ()>,
    ) -> Result<Value, GateError> {
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let (address, generation) = self.resolve_session(identity, grants, session, instance)?;
        let now = super::mcp_deliver::utc_now().map_err(|_| GateError::Unavailable)?;
        let digest = |v: Value| {
            Sha256::digest(v.to_string().as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let intent = format!(
            "archive:{}",
            digest(json!([principal.id.0, session.0, request_key]))
        );
        let task = format!("task:{intent}");
        let payload = if archived {
            format!("archive-v1:{}", digest(json!([address, self.generation])))
        } else {
            format!("unarchive-v1:{}", digest(json!([address, self.generation])))
        };
        let binding = ReceiptBinding {
            intent_id: &intent,
            principal: &principal.id.0,
            target_ref: &session.0,
            request_key,
            address: &address,
        };
        let (_gate, mut writer) = self.lock_wait()?;
        if !scope_identity_valid(writer.connection(), &binding, &generation, &self.generation)? {
            return Err(GateError::Invalid);
        }
        // Replay returns its retained result, including UNKNOWN; no second RPC.
        let previous: Option<(String,Option<String>)> = writer.connection().query_row(
            "SELECT i.payload_hash,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.principal=?1 AND i.target=?2 AND i.request_key=?3",
            params![principal.id.0,session.0,request_key], |r| Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_|GateError::Store)?;
        if let Some((hash, result)) = previous {
            if hash != payload {
                return Ok(json!({"code":"request_key_conflict","effect":"none"}));
            }
            return Ok(result.and_then(|r|serde_json::from_str(&r).ok()).unwrap_or_else(||json!({"session_ref":session.0,"code":"archive_outcome_unknown","effect":"unknown"})));
        }
        if stop_refuses(scope_held(writer.connection(), &binding)?, archived, restore_is_only_visibility) {
            return Ok(json!({"code":"human_stop","effect":"none"}));
        }
        let prepared = writer
            .prepare_intent(&NewIntent {
                intent_id: &intent,
                task_id: &task,
                principal: &principal.id.0,
                target: &session.0,
                request_key,
                payload_hash: &payload,
                now: &now,
                retain_until: "9999-12-31T23:59:59Z",
            })
            .map_err(|_| GateError::Store)?;
        if !matches!(prepared, PrepareResult::Created { .. })
            || !writer
                .claim_dispatch(&intent, &now)
                .map_err(|_| GateError::Store)?
        {
            return Err(GateError::Unavailable);
        }
        let receipt = effect(&mut writer, &address.native_session_id);
        let (state, result) = archive_outcome(receipt, &session.0, &address.native_session_id, archived);
        let tx = writer
            .connection_mut()
            .transaction()
            .map_err(|_| GateError::Store)?;
        tx.execute(
            "UPDATE intents SET state=?2,updated_at=?3 WHERE intent_id=?1",
            params![intent, state, now],
        )
        .map_err(|_| GateError::Store)?;
        tx.execute(
            "UPDATE tasks SET status='completed',result_json=?2,updated_at=?3 WHERE task_id=?1",
            params![task, result.to_string(), now],
        )
        .map_err(|_| GateError::Store)?;
        tx.commit().map_err(|_| GateError::Store)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn table_a_stop_refuses_only_bringing_a_session_back() {
        for (held, archived, refused) in [(false, true, false), (false, false, false), (true, true, false), (true, false, true)] {
            assert_eq!(super::stop_refuses(held, archived, false), refused, "held={held} archived={archived}");
            assert!(!super::stop_refuses(held, archived, true));
        }
    }
}
