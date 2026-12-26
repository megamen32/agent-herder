//! One-shot permission replies use the pinned session authority and existing
//! intent/task journal. A native acknowledgement alone is not decision proof.
use super::{GateError, ScopedAuthority, scope_held, scope_identity_valid};
use crate::{
    adapters::ahap_contract::{HarnessPermissionState, Scope, Target},
    application::reconcile::ReceiptBinding,
    auth::identity::{Caller, ConnectionIdentity, Grant},
    domain::address::{InstanceRef, SessionRef},
    store::intents::{NewIntent, PrepareResult},
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn native_state(raw: Value, target: &Target) -> Option<HarnessPermissionState> {
    let state = serde_json::from_value::<HarnessPermissionState>(raw).ok()?;
    if &state.target != target
        || state.scope != Scope::Session
        || chrono::DateTime::parse_from_rfc3339(&state.observed_at).is_err()
    {
        return None;
    }
    let mut unique = std::collections::HashSet::new();
    if state
        .pending_requests
        .iter()
        .any(|r| !valid_id(&r.id) || !unique.insert(&r.id))
    {
        return None;
    }
    Some(state)
}

pub fn actionability(raw: Value, target: &Target, id: &str) -> &'static str {
    let Some(state) = native_state(raw, target) else {
        return "unavailable";
    };
    match state.pending_requests.iter().find(|r| r.id == id) {
        Some(r) if r.can_respond == Some(true) => "actionable",
        Some(_) => "unsupported",
        None => "stale",
    }
}

/// The no-ID selected-session read exposes at most one answerable request;
/// it never chooses among a list, and an unknown or unsupported source gives no ID.
fn discover(raw: Value, target: &Target) -> Result<String, &'static str> {
    let state = native_state(raw, target).ok_or("unavailable")?;
    match state.pending_requests.as_slice() {
        [r] if r.can_respond == Some(true) => Ok(r.id.clone()),
        [] => Err("stale"),
        _ => Err("unsupported"),
    }
}

fn confirmed(raw: &Value, target: &Target, id: &str, decision: &str) -> bool {
    let receipt = &raw["permissionReplyReceipt"];
    raw["ok"] == true
        && raw["sessionId"] == target.session_id
        && receipt["receiptType"] == "permission-reply-readback-v1"
        && receipt["sessionId"] == target.session_id
        && receipt["permissionId"] == id
        && receipt["response"] == decision
        && receipt["acknowledged"] == true
        && receipt["state"] == "request_gone"
        && raw.get("nonRetryable").is_none_or(|x| x == false)
}

fn digest(v: Value) -> String {
    Sha256::digest(v.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub struct Reply<'a> {
    pub session: &'a SessionRef,
    pub instance: &'a InstanceRef,
    pub target: &'a Target,
    pub permission_id: &'a str,
    pub decision: Option<&'a str>,
}

impl ScopedAuthority {
    /// Owner callback must authorize current membership under the pinned gate,
    /// before any native read or dispatch. No retries of a claimed request.
    pub fn permission_reply(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        req: Reply<'_>,
        fresh: impl FnOnce() -> bool,
        read: impl FnOnce() -> Result<Value, ()>,
        respond: impl FnOnce(&str) -> Result<Value, ()>,
    ) -> Result<Value, GateError> {
        let Reply {
            session,
            instance,
            target,
            permission_id,
            decision,
        } = req;
        let discovery = permission_id.is_empty() && decision.is_none();
        let original_answer =
            |state: &str| json!({"target":target,"permissionId":permission_id,"state":state});
        if (!discovery && !valid_id(permission_id))
            || decision.is_some_and(|d| !matches!(d, "allow" | "deny"))
        {
            return Ok(original_answer("not_attempted"));
        }
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let (address, generation) = self.resolve_session(identity, grants, session, instance)?;
        if self.resolve_session_read(identity, grants, session, instance)?
            != (address.clone(), generation.clone())
            || target.host_id != instance.node.0
            || target.session_id != address.native_session_id
        {
            return Err(GateError::Invalid);
        }
        let (_gate, mut writer) = self.lock_wait()?;
        let scope_binding = ReceiptBinding {
            intent_id: "",
            principal: &principal.id.0,
            target_ref: &session.0,
            request_key: "panel-permission-discovery",
            address: &address,
        };
        if !scope_identity_valid(
            writer.connection(),
            &scope_binding,
            &generation,
            &self.generation,
        )? || !fresh()
        {
            return Err(GateError::Invalid);
        }
        let mut read = Some(read);
        let discovered;
        let permission_id = if discovery {
            if scope_held(writer.connection(), &scope_binding)? {
                return Ok(original_answer("unsupported"));
            }
            discovered = match read
                .take()
                .and_then(|r| r().ok())
                .map(|v| discover(v, target))
            {
                Some(Ok(id)) => id,
                Some(Err(state)) => return Ok(original_answer(state)),
                None => return Ok(original_answer("unavailable")),
            };
            discovered.as_str()
        } else {
            permission_id
        };
        let answer = |state: &str| json!({"target":target,"permissionId":if discovery&&state!="actionable" {""} else {permission_id},"state":state});
        let request_key = format!("panel-permission-v1:{}", digest(json!([permission_id])));
        let intent = format!(
            "permission:{}",
            digest(json!([principal.id.0, session.0, request_key]))
        );
        let task = format!("task:{intent}");
        let payload = decision.map(|d| {
            format!(
                "permission-v1:{}",
                digest(json!([
                    address,
                    self.generation,
                    generation,
                    target,
                    permission_id,
                    d
                ]))
            )
        });
        let binding = ReceiptBinding {
            intent_id: &intent,
            principal: &principal.id.0,
            target_ref: &session.0,
            request_key: &request_key,
            address: &address,
        };
        let previous:Option<(String,Option<String>)> = writer.connection().query_row(
            "SELECT i.payload_hash,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.principal=?1 AND i.target=?2 AND i.request_key=?3",
            params![principal.id.0,session.0,request_key], |r|Ok((r.get(0)?,r.get(1)?))
        ).optional().map_err(|_|GateError::Store)?;
        if let Some((hash, result)) = previous {
            if payload.as_ref().is_some_and(|p| p != &hash) {
                return Ok(answer("not_attempted"));
            }
            if decision.is_none() {
                return Ok(answer("unknown"));
            }
            // A retained unknown is an irreversible fence for both choices.
            return Ok(result
                .and_then(|r| serde_json::from_str(&r).ok())
                .unwrap_or_else(|| answer("unknown")));
        }
        if scope_held(writer.connection(), &binding)? {
            return Ok(answer("unsupported"));
        }
        let state = if discovery {
            "actionable"
        } else {
            read.take()
                .and_then(|r| r().ok())
                .map(|raw| actionability(raw, target, permission_id))
                .unwrap_or("unavailable")
        };
        let Some(payload) = payload else {
            return Ok(answer(state));
        };
        if state != "actionable" {
            return Ok(answer("not_attempted"));
        }
        let now = chrono::Utc::now().to_rfc3339();
        let prepared = writer
            .prepare_intent(&NewIntent {
                intent_id: &intent,
                task_id: &task,
                principal: &principal.id.0,
                target: &session.0,
                request_key: &request_key,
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
        let choice = decision.expect("payload requires exact decision");
        let gone = respond(choice).is_ok_and(|raw| confirmed(&raw, target, permission_id, choice));
        let mut result = answer(if gone { "request_gone" } else { "unknown" });
        result["response"] = json!(choice);
        let tx = writer
            .connection_mut()
            .transaction()
            .map_err(|_| GateError::Store)?;
        tx.execute(
            "UPDATE intents SET state=?2,updated_at=?3 WHERE intent_id=?1",
            params![intent, if gone { "confirmed" } else { "unknown" }, now],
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
    use super::*;
    #[test]
    fn native_actionability_only_exact_unique_pending() {
        let target = Target {
            host_id: "h".into(),
            harness: "opencode".into(),
            session_id: "s".into(),
        };
        let raw = json!({"target":target,"scope":"session","canSetMode":true,"observedAt":"2026-12-25T00:00:00Z","pendingRequests":[{"id":"p","canRespond":true}]});
        assert_eq!(actionability(raw.clone(), &target, "p"), "actionable");
        assert_eq!(actionability(raw.clone(), &target, "q"), "stale");
        let mut bad = raw.clone();
        bad["target"]["hostId"] = json!("other");
        assert_eq!(actionability(bad, &target, "p"), "unavailable");
        assert_eq!(discover(raw.clone(), &target), Ok("p".to_owned()));
        let mut bad = raw;
        bad["pendingRequests"] = json!([{"id":"p","canRespond":true},{"id":"p","canRespond":true}]);
        assert_eq!(actionability(bad.clone(), &target, "p"), "unavailable");
        assert_eq!(discover(bad, &target), Err("unavailable"));
        assert!(!valid_id("../x"));
    }
    #[test]
    fn only_exact_typed_receipt_proves_disappearance() {
        let target = Target {
            host_id: "h".into(),
            harness: "opencode".into(),
            session_id: "s".into(),
        };
        let raw = json!({"ok":true,"sessionId":"s","permissionReplyReceipt":{"receiptType":"permission-reply-readback-v1","sessionId":"s","permissionId":"p","response":"allow","acknowledged":true,"state":"request_gone"}});
        assert!(confirmed(&raw, &target, "p", "allow"));
        for (key, value) in [
            ("sessionId", json!("foreign")),
            ("permissionId", json!("other")),
            ("response", json!("deny")),
            ("acknowledged", json!(false)),
            ("state", json!("unknown")),
        ] {
            let mut wrong = raw.clone();
            wrong["permissionReplyReceipt"][key] = value;
            assert!(!confirmed(&wrong, &target, "p", "allow"));
        }
        assert!(!confirmed(&json!({"ok":true}), &target, "p", "allow"));
    }
}
