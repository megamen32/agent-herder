//! Read the existing create outcome without reissuing native create.
use super::{GateError, ScopedAuthority};
use crate::{
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource},
    domain::adapter::SendPayload,
    domain::address::{InstanceRef, SessionAddress, SessionRef},
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub(super) fn mcp_create_suffix(
    principal: &PrincipalId,
    instance: &InstanceRef,
    key: &str,
) -> Result<String, GateError> {
    let bytes = serde_json::to_vec(&("mcp-create-v1", &principal.0, instance, key))
        .map_err(|_| GateError::Invalid)?;
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

// Aggregate tasks are already durably keyed by the exact root identity. Keep
// the queued payload binding even after the aggregate advances to a receipt.
pub(super) fn queued_create_payload(
    connection: &rusqlite::Connection,
    principal: &PrincipalId,
    instance: &InstanceRef,
    key: &str,
) -> Result<Option<String>, GateError> {
    let root = format!(
        "mcp-create-intent:{}",
        mcp_create_suffix(principal, instance, key)?
    );
    let (min, max): (Option<String>, Option<String>) = connection.query_row(
        "SELECT MIN(json_extract(result_json,'$.payload_hash')), MAX(json_extract(result_json,'$.payload_hash')) FROM tasks
         WHERE principal=?1 AND json_extract(result_json,'$.kind')='fresh_create_prompt_v1'
         AND json_extract(result_json,'$.root_intent_id')=?2
         AND (json_extract(result_json,'$.queued_payload_bound')=1 OR json_extract(result_json,'$.queue_process') IS NOT NULL)",
        params![principal.0,root], |row| Ok((row.get(0)?,row.get(1)?)),
    ).map_err(|_| GateError::Store)?;
    if min != max {
        return Err(GateError::Store);
    }
    Ok(min)
}

#[derive(Debug, PartialEq, Eq)]
pub enum RecoveredCreate {
    Missing,
    Conflict,
    Pending,
    Unknown,
    DefinitelyNotSent {
        task_id: String,
        diagnostic: Option<String>,
    },
    Created {
        native_input: Option<String>,
        task_id: String,
        session: SessionRef,
        address: SessionAddress,
    },
}
/// The refusal reason kept in a durable create rejection.
pub(super) fn recorded_reason(diagnostic: Option<&str>) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(diagnostic?).ok()?;
    value["reason"]
        .as_str()
        .filter(|reason| !reason.trim().is_empty())
        .map(str::to_owned)
}

/// The answer a repeated create gives for a durable refusal: the structured
/// unsupported-settings body when one was kept, else the recorded reason.
pub(super) fn not_sent_outcome(diagnostic: Option<&str>) -> super::create_prompt::CreatePromptOutcome {
    use super::create_prompt::CreatePromptOutcome;
    let refusal = diagnostic
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|value| {
            [value["result"]["structuredContent"].clone(), value]
                .into_iter()
                .find(|body| body["code"] == "turn_settings_unsupported" && body["unsupported"].is_array())
        });
    match refusal {
        Some(body) => CreatePromptOutcome::CreateQueueFailed {
            code: "turn_settings_unsupported",
            effect: "none",
            reason: Some(body),
        },
        None => CreatePromptOutcome::CreateDefinitelyNotSent { reason: recorded_reason(diagnostic) },
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub(super) version: u8,
    pub(super) request_key: String,
    pub(super) instance: InstanceRef,
    pub(super) native_session_id: String,
    pub(super) session_ref: String,
    pub(super) parent_ref: Option<String>,
    pub(super) harness: Option<String>,
    native_parent: Option<String>,
    native_input: Option<String>,
}

/// Untagged receipts are accepted only in the legacy context that wrote them.
fn create_receipt_owner_matches(receipt: Option<&str>, owner: Option<&str>) -> bool {
    match (receipt, owner) {
        (Some(receipt), Some(owner)) => receipt == owner,
        (None, Some(owner)) => crate::adapters::profiles::profile(owner).registration,
        (_, None) => true,
    }
}

impl ScopedAuthority {
    /// Exact principal, instance, request key and create payload are required.
    /// This operation performs no native action; missing or uncertain state is
    /// never evidence that retrying an earlier create is safe.
    pub fn recover_fresh_create<'a>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        instance: &InstanceRef,
        request_key: &str,
        specification: impl Into<SendPayload<'a>>,
    ) -> Result<RecoveredCreate, GateError> {
        self.recover_create_with_options(
            identity,
            grants,
            instance,
            request_key,
            specification,
            &super::CodexCreateOptions::default(),
        )
    }

    pub(super) fn recover_create_with_options<'a>(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        instance: &InstanceRef,
        request_key: &str,
        specification: impl Into<SendPayload<'a>>,
        options: &super::CodexCreateOptions,
    ) -> Result<RecoveredCreate, GateError> {
        let target = serde_json::to_string(instance).map_err(|_| GateError::Invalid)?;
        identity
            .authorize(
                grants,
                &PrivateResource::Resource(format!("instance:{target}")),
                Action::Write,
            )
            .map_err(|_| GateError::Invalid)?;
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let specification = specification.into();
        if request_key.is_empty() || specification.is_empty() {
            return Err(GateError::Invalid);
        }
        let payload = options.payload_hash(instance, specification);
        let writer = self.read_snapshot()?;
        let db = writer.connection();
        db.execute_batch("BEGIN DEFERRED")
            .map_err(|_| GateError::Store)?;
        if queued_create_payload(db, &principal.id, instance, request_key)?
            .is_some_and(|bound| bound != payload)
        {
            return Ok(RecoveredCreate::Conflict);
        }
        let row:Option<(String,String,String,Option<String>,Option<String>)>=writer.connection().query_row(
            "SELECT i.payload_hash,i.state,i.task_id,i.native_receipt,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.principal=?1 AND i.target=?2 AND i.request_key=?3",
            params![principal.id.0,target,request_key],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(|_|GateError::Store)?;
        let Some((stored, state, task_id, receipt, diagnostic)) = row else {
            return Ok(RecoveredCreate::Missing);
        };
        if stored != payload {
            return Ok(RecoveredCreate::Conflict);
        }
        match state.as_str() {
            "prepared" | "dispatching" => Ok(RecoveredCreate::Pending),
            "unknown" => Ok(RecoveredCreate::Unknown),
            "rejected" => {
                let valid = diagnostic
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                    .is_some_and(|v| {
                        v["outcome"] == "rejected" && v["native_submit"] == "definitely_not_sent"
                    });
                if valid && receipt.is_none() {
                    Ok(RecoveredCreate::DefinitelyNotSent {
                        task_id,
                        diagnostic,
                    })
                } else {
                    Ok(RecoveredCreate::Unknown)
                }
            }
            "admitted" | "confirmed" => {
                let receipt: Receipt =
                    serde_json::from_str(receipt.as_deref().ok_or(GateError::Store)?)
                        .map_err(|_| GateError::Store)?;
                if receipt.version != 1
                    || receipt.request_key != request_key
                    || receipt.instance != *instance
                    || receipt.native_session_id.is_empty()
                    || receipt.session_ref.is_empty()
                    || !create_receipt_owner_matches(receipt.harness.as_deref(), self.owner_harness.as_deref())
                    || receipt.parent_ref.is_some()
                    || receipt.native_parent != options.parent
                    || receipt.native_input.is_some() != options.parent.is_some()
                {
                    return Err(GateError::Store);
                }
                let valid:bool=writer.connection().query_row("SELECT EXISTS(SELECT 1 FROM session_bindings b JOIN humanstop_sessions s ON s.session_ref=b.session_ref JOIN lineage l ON l.session_ref=b.session_ref WHERE b.session_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND b.native_session_id=?4 AND s.authority_generation=?5 AND l.creator_ref=?6 AND l.parent_ref IS NULL AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=b.session_ref AND scope_ref='global') AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=b.session_ref AND scope_ref='session:'||b.session_ref))",params![receipt.session_ref,instance.node.0,instance.instance_id,receipt.native_session_id,self.generation,principal.id.0],|r|r.get(0)).map_err(|_|GateError::Store)?;
                if !valid {
                    return Err(GateError::Store);
                }
                Ok(RecoveredCreate::Created {
                    native_input: receipt.native_input,
                    task_id,
                    session: SessionRef(receipt.session_ref),
                    address: SessionAddress {
                        instance: receipt.instance,
                        native_session_id: receipt.native_session_id,
                    },
                })
            }
            _ => Err(GateError::Store),
        }
    }
}

#[cfg(test)]
mod recorded_reason_tests {
    use super::recorded_reason;

    #[test]
    fn only_legacy_owners_can_recover_untagged_receipts() {
        use super::create_receipt_owner_matches;
        for (receipt, owner, expected) in [
            (None, None, true),
            (None, Some("codex"), true),
            (None, Some("new-worker"), false),
            (Some("codex"), Some("new-worker"), false),
            (Some("new-worker"), Some("new-worker"), true),
        ] {
            assert_eq!(create_receipt_owner_matches(receipt, owner), expected);
        }
    }

    #[test]
    fn a_repeated_refusal_keeps_its_recorded_reason() {
        for (diagnostic, expected) in [
            (Some(r#"{"outcome":"rejected","reason":"cwd /x"}"#), Some("cwd /x")),
            (Some(r#"{"reason":" "}"#), None),
            (Some(r#"{"reason":7}"#), None),
            (Some("not json"), None),
            (None, None),
        ] {
            assert_eq!(recorded_reason(diagnostic).as_deref(), expected, "{diagnostic:?}");
        }
    }

    #[test]
    fn a_repeated_create_keeps_the_refused_and_allowed_settings() {
        let refusal = serde_json::json!({"code":"turn_settings_unsupported","effect":"none","unsupported":["model"],"allowed":["reasoningEffort"]});
        let stored = serde_json::json!({"result":{"structuredContent":refusal,"isError":true}}).to_string();
        let flat = refusal.to_string();
        for diagnostic in [stored.as_str(), flat.as_str()] {
            let outcome = super::not_sent_outcome(Some(diagnostic));
            assert_eq!(
                outcome,
                super::super::create_prompt::CreatePromptOutcome::CreateQueueFailed {
                    code: "turn_settings_unsupported",
                    effect: "none",
                    reason: Some(refusal.clone()),
                }
            );
        }
        assert_eq!(
            super::not_sent_outcome(Some(r#"{"reason":"cwd /x"}"#)),
            super::super::create_prompt::CreatePromptOutcome::CreateDefinitelyNotSent { reason: Some("cwd /x".into()) }
        );
    }
}
