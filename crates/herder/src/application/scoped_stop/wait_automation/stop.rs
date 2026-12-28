use super::*;

/// Stop history is durable even if a foreign owner is offline through stop+release.
pub(in super::super) fn cancel_for_stop(
    c: &rusqlite::Connection,
    scope: &str,
    now: &str,
) -> std::result::Result<(), super::super::GateError> {
    c.execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES ('automation:stop-epoch',?1,'{}',1,?2) ON CONFLICT(scope,setting_key) DO UPDATE SET revision=settings.revision+1,updated_at=excluded.updated_at",
        rusqlite::params![scope,now]).map_err(|_|super::super::GateError::Store)?;
    let rows = {
        let mut stmt=c.prepare("SELECT scope,value_json FROM settings WHERE scope LIKE 'automation:canonical-wait:%' AND setting_key LIKE 'rule:%'")
            .map_err(|_|super::super::GateError::Store)?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|_| super::super::GateError::Store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| super::super::GateError::Store)?
    };
    for (rule_scope, raw) in rows {
        let Ok(rule) = serde_json::from_str::<WaitRule>(&raw) else {
            continue;
        };
        let mut affected = false;
        for proof in rule.all_proofs() {
            let held:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=?1 AND scope_ref=?2)",
                rusqlite::params![proof.session_ref,scope],|r|r.get(0)).map_err(|_|super::super::GateError::Store)?;
            affected |= held;
        }
        if !affected {
            continue;
        }
        let key = WaitAutomationApplication::state_key(&rule.rule_ref);
        let raw: Option<String> = c
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                rusqlite::params![rule_scope, key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| super::super::GateError::Store)?;
        let mut state = match raw {
            Some(raw) => match serde_json::from_str::<WaitState>(&raw) {
                Ok(s) => s,
                Err(_) => continue,
            },
            None => WaitState::new(&rule),
        };
        if matches!(
            state.phase.as_str(),
            "confirmed" | "rejected" | "failed" | "cancelled"
        ) {
            continue;
        }
        state.cancel("HumanStop cancelled this wait; releasing the hold does not reauthorize it");
        c.execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,?2,?3,1,?4) ON CONFLICT(scope,setting_key) DO UPDATE SET value_json=excluded.value_json,revision=settings.revision+1,updated_at=excluded.updated_at",
            rusqlite::params![rule_scope,key,serde_json::to_string(&state).map_err(|_|super::super::GateError::Store)?,now]).map_err(|_|super::super::GateError::Store)?;
    }
    Ok(())
}
/// Resolve the original key under the same gate as the actual handoff.
pub(in super::super) fn migration_origin_key(
    c: &rusqlite::Connection,
    principal: &str,
    target: &str,
    key: &str,
    address: &crate::domain::address::SessionAddress,
) -> std::result::Result<Option<String>, super::super::GateError> {
    let Some(reference) = key.strip_prefix("wait-wake:") else {
        return Ok(None);
    };
    let raw: String = c
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params![
                WaitAutomationApplication::scope(principal),
                WaitAutomationApplication::rule_key(reference)
            ],
            |r| r.get(0),
        )
        .map_err(|_| super::super::GateError::Store)?;
    let rule = WaitAutomationApplication::decode_rule(&raw, principal, Some(reference))
        .map_err(|_| super::super::GateError::Store)?;
    if rule.session_ref != target || rule.target.owner.address() != *address {
        return Err(super::super::GateError::Invalid);
    }
    Ok(Some(rule.request_key))
}

pub(in super::super) fn wake_cancelled(
    c: &rusqlite::Connection,
    principal: &str,
    target: &str,
    key: &str,
) -> std::result::Result<bool, super::super::GateError> {
    let Some(reference) = key.strip_prefix("wait-wake:") else {
        return super::super::mcp_stop::stall::cancelled(c, principal, target, key);
    };
    let scope = WaitAutomationApplication::scope(principal);
    let raw: String = c
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params![scope, WaitAutomationApplication::rule_key(reference)],
            |r| r.get(0),
        )
        .map_err(|_| super::super::GateError::Store)?;
    let rule = WaitAutomationApplication::decode_rule(&raw, principal, Some(reference))
        .map_err(|_| super::super::GateError::Store)?;
    if rule.session_ref != target {
        return Err(super::super::GateError::Invalid);
    }
    let raw: String = c
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params![scope, WaitAutomationApplication::state_key(reference)],
            |r| r.get(0),
        )
        .map_err(|_| super::super::GateError::Store)?;
    let state: WaitState =
        serde_json::from_str(&raw).map_err(|_| super::super::GateError::Store)?;
    if state.wake_cancelled || state.phase != "dispatching" {
        return Ok(true);
    }
    for proof in rule
        .all_proofs()
        .filter(|p| p.authority_ref == rule.target.authority_ref)
    {
        let address = proof.owner.address();
        let binding = super::super::ReceiptBinding {
            intent_id: "wait-handoff",
            principal,
            target_ref: &proof.session_ref,
            request_key: "wait-proof",
            address: &address,
        };
        if !super::super::scope_identity_valid(
            c,
            &binding,
            &proof.scope_generation,
            &proof.authority_generation,
        )? || wait_sources::stop_epochs(c, &proof.session_ref)
            .map_err(|_| super::super::GateError::Store)?
            != proof.stop_epochs
        {
            return Ok(true);
        }
    }
    Ok(false)
}
