use super::*;
use crate::domain::address::InstanceRef;
use crate::{adapters::codex::control::CodexControl, domain::turn_settings::TurnSettings};
use serde_json::{Value, json};

fn save(
    writer: &Writer,
    scope: &str,
    key: &str,
    value: &Value,
    now: &str,
) -> Result<(), GateError> {
    writer.connection().execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
        VALUES (?1,?2,?3,1,?4) ON CONFLICT(scope,setting_key) DO UPDATE SET value_json=excluded.value_json,
        revision=settings.revision+1,updated_at=excluded.updated_at",params![scope,key,value.to_string(),now])
        .map_err(|_|GateError::Store)?;
    Ok(())
}
impl ScopedAuthority {
    pub fn update_codex_defaults(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        native: &CodexControl,
        settings: &TurnSettings,
    ) -> Result<Value, Value> {
        if settings == &TurnSettings::default() {
            return Err(json!({"code":"settings_required","effect":"none"}));
        }
        let (address, _) = self
            .resolve_session(identity, grants, session, instance)
            .map_err(|_| json!({"code":"session_grant_required","effect":"none"}))?;
        let (_gate, _writer) = self
            .lock()
            .map_err(|_| json!({"code":"authority_unavailable","effect":"none"}))?;
        let observed = native.update_defaults(&address.native_session_id, settings)?;
        Ok(json!({"message":"applies from the next turn","observed":observed}))
    }
}

pub(super) fn submit<C: BoundedNativeHandoff>(
    writer: &Writer,
    b: &ReceiptBinding<'_>,
    plan: DispatchPlan,
    message: SendPayload<'_>,
    now: &str,
    control: &C,
) -> Result<Result<Admission, SubmitError>, GateError> {
    use crate::domain::turn_settings::{decide, suggest};
    let current = match control.current_turn_settings(&plan.target) {
        Ok(current) => current,
        Err(error) => return Ok(Err(error)),
    };
    let explicit = message.settings.cloned().unwrap_or_default();
    let (policy, class) = suggest(message.text);
    let decision = decide(&explicit, &current, &policy, class);
    save(
        writer,
        b.intent_id,
        "codex.turn_decision",
        &json!(decision),
        now,
    )?;
    let mut payload = message;
    payload.decision = Some(&decision.settings);
    let outcome = control.submit_bounded_payload(plan, payload, &RequestKey(b.request_key.into()));
    Ok(outcome)
}

pub(super) fn stored_decision(
    db: &rusqlite::Connection,
    intent: &str,
) -> Result<Option<Value>, GateError> {
    use rusqlite::OptionalExtension;
    let raw: Option<String> = db
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key='codex.turn_decision'",
            [intent],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| GateError::Store)?;
    raw.map(|s| serde_json::from_str(&s).map_err(|_| GateError::Store))
        .transpose()
}
