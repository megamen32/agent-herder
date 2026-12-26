//! One-shot permission replies use the pinned session authority and existing
//! intent/task journal. A native acknowledgement alone is not decision proof.
use super::{GateError, ScopedAuthority, scope_held, scope_identity_valid};
use crate::{
    adapters::ahap_contract::{HarnessPermissionState, PermissionReplyDetail, Scope, Target},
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct Selection {
    id: String,
    detail: PermissionReplyDetail,
    position: u32,
    pending_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NoSelection {
    state: &'static str,
    pending_count: Option<u32>,
}

// Preserve the complete native order and count, but disclose only one
// answerable request. A caller-supplied ID is exact, never a fallback search.
fn select(raw: Value, target: &Target, exact: Option<&str>) -> Result<Selection, NoSelection> {
    let unavailable = || NoSelection {
        state: "unavailable",
        pending_count: None,
    };
    let state = native_state(raw, target).ok_or_else(unavailable)?;
    let pending_count = u32::try_from(state.pending_requests.len()).map_err(|_| unavailable())?;
    let miss = |state| NoSelection {
        state,
        pending_count: Some(pending_count),
    };
    let replyable = |index: usize, row: &crate::adapters::ahap_contract::PendingRequest| {
        if row.can_respond != Some(true) {
            return None;
        }
        let detail = PermissionReplyDetail::from_pending(row)?;
        Some(Selection {
            id: row.id.clone(),
            detail,
            position: u32::try_from(index + 1).ok()?,
            pending_count,
        })
    };
    let first = state
        .pending_requests
        .iter()
        .enumerate()
        .find_map(|(i, row)| replyable(i, row));
    if let Some(id) = exact {
        // A stale explicit target cannot skip earlier replyable work, and
        // never silently retargets to the first row.
        if !state.pending_requests.iter().any(|row| row.id == id) {
            return Err(miss("stale"));
        }
        return first
            .filter(|selection| selection.id == id)
            .ok_or_else(|| miss("unsupported"));
    }
    first.ok_or_else(|| {
        miss(if pending_count == 0 {
            "stale"
        } else {
            "unsupported"
        })
    })
}

pub fn valid_detail_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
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

/// Decide from the retained journal only. This must precede pending native
/// observation, including a hold or changed order after an earlier dispatch.
#[derive(Debug, PartialEq)]
enum RetainedDecision {
    Fresh,
    Replay(Value),
    Refuse(&'static str),
}

fn decide_retained(
    previous: Option<(&str, Option<&str>)>,
    payload: Option<&str>,
) -> RetainedDecision {
    let Some((hash, result)) = previous else {
        return RetainedDecision::Fresh;
    };
    if payload.is_some_and(|p| p != hash) {
        return RetainedDecision::Refuse("not_attempted");
    }
    if payload.is_none() {
        return RetainedDecision::Refuse("unknown");
    }
    // An absent or malformed retained result remains a one-shot fence.
    result
        .and_then(|r| serde_json::from_str(r).ok())
        .map(RetainedDecision::Replay)
        .unwrap_or(RetainedDecision::Refuse("unknown"))
}

/// Decide only from observations made before a durable claim. UNKNOWN after
/// any native dispatch remains a journal receipt, not a new pending decision.
#[derive(Debug, PartialEq, Eq)]
enum PendingDecision {
    Refuse(&'static str),
    Show,
    Changed,
    Send,
}

fn decide_pending(
    held: bool,
    has_payload: bool,
    expected_hash: Option<&str>,
    observed_hash: Option<&str>,
) -> PendingDecision {
    if held {
        return PendingDecision::Refuse("unsupported");
    }
    let Some(observed) = observed_hash else {
        return PendingDecision::Refuse("not_attempted");
    };
    if !has_payload {
        return PendingDecision::Show;
    }
    if expected_hash != Some(observed) {
        return PendingDecision::Changed;
    }
    PendingDecision::Send
}

pub struct Reply<'a> {
    pub session: &'a SessionRef,
    pub instance: &'a InstanceRef,
    pub target: &'a Target,
    pub permission_id: &'a str,
    pub decision: Option<&'a str>,
    pub detail_hash: Option<&'a str>,
}

impl ScopedAuthority {
    /// Owner callback must authorize current membership under the pinned gate,
    /// before any native read or dispatch. No retries of a claimed request.
    pub fn permission_reply(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        req: Reply<'_>,
        fresh: impl Fn() -> bool,
        read: impl FnOnce() -> Result<Value, ()>,
        respond: impl FnOnce(&str, &PermissionReplyDetail) -> Result<Value, ()>,
    ) -> Result<Value, GateError> {
        let Reply {
            session,
            instance,
            target,
            permission_id,
            decision,
            detail_hash,
        } = req;
        let discovery = permission_id.is_empty() && decision.is_none();
        let original_answer =
            |state: &str| json!({"target":target,"permissionId":permission_id,"state":state});
        if (!discovery && !valid_id(permission_id))
            || decision.is_some_and(|d| {
                !matches!(d, "allow" | "deny") || !detail_hash.is_some_and(valid_detail_hash)
            })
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
        let scope_binding = ReceiptBinding {
            intent_id: "",
            principal: &principal.id.0,
            target_ref: &session.0,
            request_key: "panel-permission-discovery",
            address: &address,
        };
        let verify = |writer: &crate::store::Writer| -> Result<(), GateError> {
            if !scope_identity_valid(
                writer.connection(),
                &scope_binding,
                &generation,
                &self.generation,
            )? || !fresh()
            {
                return Err(GateError::Invalid);
            }
            Ok(())
        };
        let mut read = Some(read);
        // Read-only discovery/targeted actionability performs native I/O
        // outside the write gate; verify binding and dual grants before and
        // after the read. A mutation keeps the shared admission fence.
        let snapshot = if decision.is_none() {
            {
                let (_gate, writer) = self.lock_wait()?;
                verify(&writer)?;
                if scope_held(writer.connection(), &scope_binding)? {
                    return Ok(original_answer("unsupported"));
                }
            }
            read.take().and_then(|r| r().ok())
        } else {
            None
        };
        let (_gate, mut writer) = self.lock_wait()?;
        verify(&writer)?;
        let read_selection = if decision.is_none() {
            if scope_held(writer.connection(), &scope_binding)? {
                return Ok(original_answer("unsupported"));
            }
            match snapshot.map(|raw| {
                select(
                    raw,
                    target,
                    if discovery { None } else { Some(permission_id) },
                )
            }) {
                Some(Ok(selection)) => Some(selection),
                Some(Err(miss)) => {
                    let mut answer = original_answer(miss.state);
                    if let Some(count) = miss.pending_count {
                        answer["pendingCount"] = json!(count);
                    }
                    return Ok(answer);
                }
                None => return Ok(original_answer("unavailable")),
            }
        } else {
            None
        };
        let permission_id = if discovery {
            read_selection.as_ref().expect("read discovery").id.as_str()
        } else {
            permission_id
        };
        let answer = |state: &str| {
            let mut value = json!({"target":target,"permissionId":if discovery&&state!="actionable"{""}else{permission_id},"state":state});
            if let Some(selection) = &read_selection {
                value["pendingCount"] = json!(selection.pending_count);
                if state == "actionable" {
                    value["position"] = json!(selection.position);
                }
            }
            value
        };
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
                    detail_hash,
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
        match decide_retained(
            previous
                .as_ref()
                .map(|(hash, result)| (hash.as_str(), result.as_deref())),
            payload.as_deref(),
        ) {
            RetainedDecision::Replay(result) => return Ok(result),
            RetainedDecision::Refuse(state) => return Ok(answer(state)),
            RetainedDecision::Fresh => {}
        }
        // Native observation still occurs only after the retained check and
        // never while a hold is present. The write gate remains pinned.
        let held = scope_held(writer.connection(), &binding)?;
        let detail = if held {
            None
        } else if let Some(selection) = &read_selection {
            Some(selection.detail.clone())
        } else {
            // The displayed ID remains the only possible mutation target.
            read.take()
                .and_then(|r| r().ok())
                .and_then(|raw| select(raw, target, Some(permission_id)).ok())
                .map(|selection| selection.detail)
        };
        let displayed_hash = detail.as_ref().map(|detail| {
            digest(json!([
                address,
                self.generation,
                generation,
                target,
                permission_id,
                detail
            ]))
        });
        match decide_pending(
            held,
            payload.is_some(),
            detail_hash,
            displayed_hash.as_deref(),
        ) {
            PendingDecision::Refuse(state) => return Ok(answer(state)),
            PendingDecision::Show => {
                let mut result = answer("actionable");
                result["detail"] = json!(detail);
                result["detailHash"] = json!(displayed_hash);
                return Ok(result);
            }
            PendingDecision::Changed => {
                // Only this before-claim receipt proves no native reply was sent.
                let mut result = answer("detail_changed");
                result["detailHash"] = json!(detail_hash);
                result["response"] = json!(decision);
                result["nonRetryable"] = json!(false);
                return Ok(result);
            }
            PendingDecision::Send => {}
        }
        let (Some(payload), Some(detail)) = (payload, detail) else {
            return Err(GateError::Invalid);
        };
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
        let gone = respond(choice, &detail)
            .is_ok_and(|raw| confirmed(&raw, target, permission_id, choice));
        let mut result = answer(if gone { "request_gone" } else { "unknown" });
        result["response"] = json!(choice);
        result["detailHash"] = json!(detail_hash);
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
    fn retained_decision_table_preserves_replay_precedence() {
        let cases = [
            (None, Some("admitted"), RetainedDecision::Fresh),
            (None, None, RetainedDecision::Fresh),
            (
                Some(("old", Some("{\"state\":\"request_gone\"}"))),
                Some("different"),
                RetainedDecision::Refuse("not_attempted"),
            ),
            (
                Some(("old", Some("not JSON"))),
                Some("different"),
                RetainedDecision::Refuse("not_attempted"),
            ),
            (
                Some(("old", Some("{\"state\":\"request_gone\"}"))),
                None,
                RetainedDecision::Refuse("unknown"),
            ),
            (
                Some(("old", Some("{\"state\":\"request_gone\"}"))),
                Some("old"),
                RetainedDecision::Replay(json!({"state":"request_gone"})),
            ),
            (
                Some(("old", Some("{\"state\":\"unknown\"}"))),
                Some("old"),
                RetainedDecision::Replay(json!({"state":"unknown"})),
            ),
            (
                Some(("old", None)),
                Some("old"),
                RetainedDecision::Refuse("unknown"),
            ),
            (
                Some(("old", Some("not JSON"))),
                Some("old"),
                RetainedDecision::Refuse("unknown"),
            ),
            (
                Some(("old", Some("null"))),
                Some("old"),
                RetainedDecision::Replay(Value::Null),
            ),
        ];
        for (previous, payload, expected) in cases {
            assert_eq!(decide_retained(previous, payload), expected);
        }
    }

    #[test]
    fn pending_decision_table_preserves_before_claim_outcomes() {
        let cases = [
            (
                true,
                false,
                None,
                None,
                PendingDecision::Refuse("unsupported"),
            ),
            (
                true,
                true,
                Some("same"),
                Some("same"),
                PendingDecision::Refuse("unsupported"),
            ),
            (
                false,
                true,
                Some("old"),
                None,
                PendingDecision::Refuse("not_attempted"),
            ),
            (false, false, None, Some("current"), PendingDecision::Show),
            (
                false,
                false,
                Some("old"),
                Some("current"),
                PendingDecision::Show,
            ),
            (
                false,
                true,
                Some("old"),
                Some("current"),
                PendingDecision::Changed,
            ),
            (false, true, None, Some("current"), PendingDecision::Changed),
            (
                false,
                true,
                Some("current"),
                Some("current"),
                PendingDecision::Send,
            ),
        ];
        for (held, has_payload, expected_hash, observed_hash, expected) in cases {
            assert_eq!(
                decide_pending(held, has_payload, expected_hash, observed_hash),
                expected
            );
        }
    }

    #[test]
    fn native_actionability_only_exact_unique_pending() {
        let target = Target {
            host_id: "h".into(),
            harness: "opencode".into(),
            session_id: "s".into(),
        };
        let raw = json!({"target":target,"scope":"session","canSetMode":true,"observedAt":"2026-12-25T00:00:00Z","pendingRequests":[{"id":"p","canRespond":true,"toolName":"Fixture tool","command":"printf fixture"}]});
        assert!(select(raw.clone(), &target, Some("p")).is_ok());
        assert_eq!(
            select(raw.clone(), &target, Some("q")).unwrap_err(),
            NoSelection {
                state: "stale",
                pending_count: Some(1)
            }
        );
        let mut bad = raw.clone();
        bad["target"]["hostId"] = json!("other");
        assert_eq!(
            select(bad, &target, Some("p")).unwrap_err().state,
            "unavailable"
        );
        assert_eq!(select(raw.clone(), &target, None).unwrap().id, "p");
        let mut bad = raw;
        bad["pendingRequests"] = json!([{"id":"p","canRespond":true},{"id":"p","canRespond":true}]);
        assert_eq!(
            select(bad.clone(), &target, Some("p")).unwrap_err().state,
            "unavailable"
        );
        assert_eq!(
            select(bad, &target, None).unwrap_err(),
            NoSelection {
                state: "unavailable",
                pending_count: None
            }
        );
        assert!(!valid_id("../x"));
    }
    #[test]
    fn first_replyable_preserves_source_order_and_all_pending_count() {
        let target = Target {
            host_id: "h".into(),
            harness: "opencode".into(),
            session_id: "s".into(),
        };
        let raw = json!({"target":target,"scope":"session","canSetMode":false,"observedAt":"2026-12-25T00:00:00Z","pendingRequests":[
            {"id":"native","canRespond":false,"command":"native"},
            {"id":"b","canRespond":true,"command":"second"},
            {"id":"a","canRespond":true,"command":"third"}]});
        let first = select(raw.clone(), &target, None).unwrap();
        assert_eq!(
            (first.id.as_str(), first.position, first.pending_count),
            ("b", 2, 3)
        );
        assert_eq!(
            select(raw.clone(), &target, Some("a")).unwrap_err(),
            NoSelection {
                state: "unsupported",
                pending_count: Some(3)
            }
        );
        let mut after = raw.clone();
        after["pendingRequests"].as_array_mut().unwrap().remove(1);
        let exact = select(after, &target, Some("a")).unwrap();
        assert_eq!(
            (exact.id.as_str(), exact.position, exact.pending_count),
            ("a", 2, 2)
        );
        let missing = select(raw.clone(), &target, Some("missing")).unwrap_err();
        assert_eq!(
            missing,
            NoSelection {
                state: "stale",
                pending_count: Some(3)
            }
        );
        let mut missing_detail = raw.clone();
        missing_detail["pendingRequests"][1]["command"] = json!(" ");
        assert_eq!(select(missing_detail, &target, None).unwrap().id, "a");
        let mut unavailable = raw;
        unavailable["pendingRequests"] = json!([{"id":"native","canRespond":false}]);
        assert_eq!(
            select(unavailable, &target, None).unwrap_err(),
            NoSelection {
                state: "unsupported",
                pending_count: Some(1)
            }
        );
    }
    #[test]
    fn meaningful_plain_text_is_bounded_without_truncating_the_binding() {
        for (detail, valid) in [
            (
                json!({"toolName":"Fixture","command":"printf \nfixture"}),
                true,
            ),
            (json!({"reason":"  "}), false),
            (json!({"command":"x".repeat(8193)}), false),
            (json!({"command":"\u{202e}fixture"}), false),
            (json!({"command":"a\u{0000}b"}), false),
            (json!({"command":"<literal>"}), true),
        ] {
            let detail: PermissionReplyDetail = serde_json::from_value(detail).unwrap();
            assert_eq!(detail.valid(), valid);
        }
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
