use super::*;

/// Called in the canonical stop transaction. A released HumanStop never
/// reauthorizes an older pending process wake.
pub(in crate::application::scoped_stop) fn cancel_for_stop(
    c: &rusqlite::Connection,
    scope: &str,
    now: &str,
) -> Result<(), crate::application::scoped_stop::GateError> {
    let mut select=c.prepare("SELECT scope,setting_key,value_json FROM settings WHERE scope LIKE 'automation:process-completion:%' AND setting_key LIKE 'rule:%'")
        .map_err(|_|crate::application::scoped_stop::GateError::Store)?;
    let rows = select
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|_| crate::application::scoped_stop::GateError::Store)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| crate::application::scoped_stop::GateError::Store)?;
    drop(select);
    for (rule_scope, _key, raw) in rows {
        let Ok(rule) = serde_json::from_str::<ProcessRule>(&raw) else {
            continue;
        };
        let affected:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=?1 AND scope_ref=?2)",
            rusqlite::params![rule.session_ref,scope],|r|r.get(0)).map_err(|_|crate::application::scoped_stop::GateError::Store)?;
        if !affected {
            continue;
        }
        let key = ProcessAutomationApplication::state_key(&rule.rule_ref);
        let raw: Option<String> = c
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                rusqlite::params![rule_scope, key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| crate::application::scoped_stop::GateError::Store)?;
        let mut state: WaitState = match raw {
            Some(raw) => match serde_json::from_str(&raw) {
                Ok(state) => state,
                Err(_) => continue,
            },
            None => WaitState::phase("prepared"),
        };
        if matches!(state.phase.as_str(), "ready" | "confirmed" | "rejected") {
            continue;
        }
        state.phase = "cancelled".into();
        state.wake_cancelled = true;
        state.cancel_generation = state.cancel_generation.saturating_add(1);
        state.detail = Some(format!(
            "HumanStop cancelled wake for {scope}; execution remains supervised"
        ));
        let value = serde_json::to_string(&state)
            .map_err(|_| crate::application::scoped_stop::GateError::Store)?;
        c.execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,?2,?3,1,?4) ON CONFLICT(scope,setting_key) DO UPDATE SET value_json=excluded.value_json,revision=settings.revision+1,updated_at=excluded.updated_at",
            rusqlite::params![rule_scope,key,value,now]).map_err(|_|crate::application::scoped_stop::GateError::Store)?;
    }
    Ok(())
}
/// Recover the original registration key from the authoritative durable rule.
/// The caller retains the handoff gate through this read and native admission.
pub(in crate::application::scoped_stop) fn migration_origin_key(
    c: &rusqlite::Connection,
    principal: &str,
    target: &str,
    key: &str,
) -> Result<Option<String>, crate::application::scoped_stop::GateError> {
    let Some(reference) = key.strip_prefix("process-wake:") else {
        return Ok(None);
    };
    let raw: String = c
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params![
                ProcessAutomationApplication::scope(principal),
                ProcessAutomationApplication::rule_key(reference)
            ],
            |r| r.get(0),
        )
        .map_err(|_| crate::application::scoped_stop::GateError::Store)?;
    let rule: ProcessRule = serde_json::from_str(&raw)
        .map_err(|_| crate::application::scoped_stop::GateError::Store)?;
    if rule.session_ref != target || rule.principal != principal || rule.rule_ref != reference {
        return Err(crate::application::scoped_stop::GateError::Invalid);
    }
    Ok(Some(rule.request_key))
}

pub(in crate::application::scoped_stop) fn wake_cancelled(
    c: &rusqlite::Connection,
    principal: &str,
    target: &str,
    request_key: &str,
) -> Result<bool, crate::application::scoped_stop::GateError> {
    let Some(rule_ref) = request_key.strip_prefix("process-wake:") else {
        return Ok(false);
    };
    let scope = ProcessAutomationApplication::scope(principal);
    let raw: String = c
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params![scope, ProcessAutomationApplication::rule_key(rule_ref)],
            |r| r.get(0),
        )
        .map_err(|_| crate::application::scoped_stop::GateError::Store)?;
    let rule: ProcessRule = serde_json::from_str(&raw)
        .map_err(|_| crate::application::scoped_stop::GateError::Store)?;
    if rule.session_ref != target || rule.principal != principal {
        return Err(crate::application::scoped_stop::GateError::Invalid);
    }
    let raw: String = c
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params![scope, ProcessAutomationApplication::state_key(rule_ref)],
            |r| r.get(0),
        )
        .map_err(|_| crate::application::scoped_stop::GateError::Store)?;
    let state: WaitState = serde_json::from_str(&raw)
        .map_err(|_| crate::application::scoped_stop::GateError::Store)?;
    Ok(state.wake_cancelled || matches!(state.phase.as_str(), "paused" | "cancelled" | "ready"))
}
