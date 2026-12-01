//! Revision-bound ZCode queue commands use the owner's ordinary intent journal.
//! The pinned HumanStop gate spans native query, possible dispatch and receipt.
use super::{
    GateError, PinnedTargetGateGuard, ReceiptBinding, ScopedAuthority, Writer, authorize_session,
    scope_allowed, scope_identity_valid, wait_automation::WaitAutomationApplication,
};
use crate::{
    auth::identity::{ConnectionIdentity, Grant},
    domain::address::{SessionAddress, SessionRef},
    store::intents::{NewIntent, PrepareResult},
};
use rusqlite::params;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub enum QueueAdmission {
    Stored(Value),
    Pending(QueueAttempt),
}

pub struct QueueAttempt {
    _gate: PinnedTargetGateGuard,
    writer: Writer,
    id: String,
    job: String,
    pub allow_send: bool,
    pub dispatch_epoch: Option<String>,
}

impl ScopedAuthority {
    pub fn prepare_zcode_queue(
        &self,
        identity: &ConnectionIdentity,
        grant: &Grant,
        session: &SessionRef,
        address: &SessionAddress,
        generation: &str,
        input_id: &str,
        revision: u64,
    ) -> Result<QueueAdmission, GateError> {
        if input_id.trim().is_empty() || input_id.len() > 512 || revision > (1u64 << 53) - 1 {
            return Err(GateError::Invalid);
        }
        let principal = &grant.principal.0;
        let key = json!([principal, address, input_id]).to_string();
        let digest = Sha256::digest(key.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let id = format!("zcode-resume:{digest}");
        let job = format!("zcode-job:{digest}");
        let binding = ReceiptBinding {
            principal,
            intent_id: &id,
            target_ref: &session.0,
            request_key: input_id,
            address,
        };
        authorize_session(identity, std::slice::from_ref(grant), &binding)?;
        let (guard, mut writer) = self.lock()?;
        if !scope_identity_valid(writer.connection(), &binding, generation, &self.generation)? {
            return Err(GateError::Invalid);
        }
        let now = super::registration::utc_now().map_err(|_| GateError::Store)?;
        let payload = format!("zcode-resume-v1:{revision}");
        let reservation = writer
            .prepare_intent(&NewIntent {
                intent_id: &id,
                task_id: &job,
                principal,
                target: &session.0,
                request_key: input_id,
                payload_hash: &payload,
                now: &now,
                retain_until: "9999-12-31T23:59:59Z",
            })
            .map_err(|_| GateError::Store)?;
        if matches!(reservation, PrepareResult::Conflict { .. }) {
            return Err(GateError::Invalid);
        }
        let (state, result): (String, Option<String>) = writer
            .connection()
            .query_row(
                "SELECT state,native_receipt FROM intents WHERE intent_id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| GateError::Store)?;
        if let Some(result) = result {
            return Ok(QueueAdmission::Stored(
                serde_json::from_str(&result).map_err(|_| GateError::Store)?,
            ));
        }
        let recovering = match state.as_str() {
            "prepared" => false,
            "dispatching" => true,
            _ => return Err(GateError::Invalid),
        };
        let dispatch_epoch = writer
            .connection()
            .query_row(
                "SELECT json_extract(result_json,'$.dispatchEpoch') FROM tasks WHERE task_id=?1",
                [&job],
                |row| row.get(0),
            )
            .map_err(|_| GateError::Store)?;
        let allow_send =
            scope_allowed(writer.connection(), &binding, generation, &self.generation)?
                && !self
                    .migration_for_address(writer.connection(), address, input_id)?
                    .blocked
                && WaitAutomationApplication::blocking_rules_locked(
                    &writer,
                    principal,
                    &session.0,
                    &address.instance,
                )
                .map_err(|_| GateError::Store)?
                .is_empty();
        if !recovering
            && !writer
                .claim_dispatch(&id, &now)
                .map_err(|_| GateError::Store)?
        {
            return Err(GateError::Store);
        }
        Ok(QueueAdmission::Pending(QueueAttempt {
            _gate: guard,
            writer,
            id,
            job,
            allow_send,
            dispatch_epoch,
        }))
    }
}

impl QueueAttempt {
    pub fn mark_dispatch(&mut self, epoch: &str) -> Result<(), GateError> {
        if let Some(recorded) = &self.dispatch_epoch {
            return if recorded == epoch {
                Ok(())
            } else {
                Err(GateError::Invalid)
            };
        }
        let updated = self
            .writer
            .connection()
            .execute(
                "UPDATE tasks SET result_json=?2 WHERE task_id=?1 AND result_json IS NULL",
                params![self.job, json!({"dispatchEpoch":epoch}).to_string()],
            )
            .map_err(|_| GateError::Store)?;
        if updated != 1 {
            return Err(GateError::Invalid);
        }
        self.dispatch_epoch = Some(epoch.into());
        Ok(())
    }

    /// Only confirmed effects and definite no-write decisions are terminal.
    /// If the native acknowledgement is lost, leave the reservation for query.
    pub fn finish(mut self, result: &Value, accepted: bool) -> Result<(), GateError> {
        let now = super::registration::utc_now().map_err(|_| GateError::Store)?;
        let raw = result.to_string();
        let tx = self
            .writer
            .connection_mut()
            .transaction()
            .map_err(|_| GateError::Store)?;
        let changed = tx.execute(
            "UPDATE intents SET state=?2,native_receipt=?3,updated_at=?4 WHERE intent_id=?1 AND state='dispatching'",
            params![self.id, if accepted { "confirmed" } else { "rejected" }, raw, now],
        ).map_err(|_| GateError::Store)?;
        if changed != 1 {
            return Err(GateError::Store);
        }
        tx.execute(
            "UPDATE tasks SET status=?2,result_json=?3,updated_at=?4 WHERE task_id=?1",
            params![
                self.job,
                if accepted { "completed" } else { "failed" },
                raw,
                now
            ],
        )
        .map_err(|_| GateError::Store)?;
        tx.commit().map_err(|_| GateError::Store)
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QueueTarget {
    pub host_id: String,
    pub harness: ZcodeHarness,
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ZcodeHarness {
    Zcode,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionQueue {
    Get {
        #[serde(flatten)]
        target: QueueTarget,
    },
    Resume {
        #[serde(flatten)]
        target: QueueTarget,
        #[serde(rename = "inputId")]
        input_id: String,
        #[serde(rename = "expectedRevision")]
        expected_revision: u64,
    },
}

impl SessionQueue {
    pub fn target(&self) -> &QueueTarget {
        match self {
            Self::Get { target } | Self::Resume { target, .. } => target,
        }
    }

    pub fn unavailable(&self) -> Value {
        match self {
            Self::Get { target } => {
                json!({"available":false,"target":target,"error":"native queue unavailable"})
            }
            Self::Resume {
                target, input_id, ..
            } => {
                json!({"target":target,"inputId":input_id,"state":"not_attempted","nonRetryable":false,"error":"native queue unavailable"})
            }
        }
    }
}

pub fn automation_held(workspace: &std::path::Path) -> bool {
    let state_dir = std::env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR")
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| {
                std::path::PathBuf::from(home).join(".local/state/agent-herder/autopilot-live")
            })
        });
    state_dir
        .is_none_or(|dir| super::recovery_handoff::automation_disarm_held(&dir, "zcode", workspace))
}
