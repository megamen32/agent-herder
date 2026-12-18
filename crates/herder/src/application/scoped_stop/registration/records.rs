use super::*;

pub(super) fn digest<T: Serialize>(value: &T) -> Result<String, RegistrationError> {
    let bytes = serde_json::to_vec(value).map_err(|_| RegistrationError::InvalidInput)?;
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub(super) fn registration_payload(
    instance: &InstanceRef,
    harness: &str,
    native: &str,
    workspace: Option<&WorkspaceDeclaration>,
) -> Result<String, RegistrationError> {
    digest(&(1u8, instance, harness, native, workspace))
}

pub(super) fn workspace_scope(session: &SessionRef) -> String {
    format!("session:{}", session.0)
}

/// Read only after the caller has authorized this exact session. This helper
/// shares the caller's transaction and does not infer access from a path.
pub fn read_workspace(
    db: &Connection,
    session: &SessionRef,
) -> Result<WorkspaceState, RegistrationError> {
    if !valid(&session.0) {
        return Err(RegistrationError::InvalidInput);
    }
    let row: Option<(String, i64, String)> = db
        .query_row(
            "SELECT value_json,revision,updated_at FROM settings WHERE scope=?1 AND setting_key=?2",
            params![workspace_scope(session), WORKSPACE_KEY],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    match row {
        None => Ok(WorkspaceState {
            workspace: None,
            revision: 0,
            updated_at: None,
        }),
        Some((raw, revision, updated_at)) => {
            if raw.len() > 65536 || revision <= 0 || !valid(&updated_at) {
                return Err(RegistrationError::Store);
            }
            let workspace: Option<WorkspaceDeclaration> =
                serde_json::from_str(&raw).map_err(|_| RegistrationError::Store)?;
            validate_workspace(workspace.as_ref()).map_err(|_| RegistrationError::Store)?;
            Ok(WorkspaceState {
                workspace,
                revision: revision as u64,
                updated_at: Some(updated_at),
            })
        }
    }
}

pub(super) fn write_workspace(
    tx: &Transaction<'_>,
    session: &SessionRef,
    workspace: Option<&WorkspaceDeclaration>,
    now: &str,
) -> Result<WorkspaceState, RegistrationError> {
    let previous = read_workspace(tx, session)?;
    if previous.workspace.as_ref() == workspace {
        return Ok(previous);
    }
    let revision = previous
        .revision
        .checked_add(1)
        .filter(|v| *v <= i64::MAX as u64)
        .ok_or(RegistrationError::Store)?;
    let raw = serde_json::to_string(&workspace).map_err(|_| RegistrationError::Store)?;
    tx.execute(
        "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(scope,setting_key) DO UPDATE SET value_json=excluded.value_json,revision=excluded.revision,updated_at=excluded.updated_at",
        params![workspace_scope(session),WORKSPACE_KEY,raw,revision as i64,now],
    )?;
    Ok(WorkspaceState {
        workspace: workspace.cloned(),
        revision,
        updated_at: Some(now.into()),
    })
}

pub(super) fn record_completed<T: Serialize>(
    tx: &Transaction<'_>,
    principal: &str,
    target: &str,
    key: &str,
    payload_hash: &str,
    receipt: Option<&str>,
    result: &T,
    now: &str,
) -> Result<(), RegistrationError> {
    let id = digest(&("registration-operation-v1", principal, target, key))?;
    let task = format!("task:registry:{id}");
    let intent = format!("intent:registry:{id}");
    let result = serde_json::to_string(result).map_err(|_| RegistrationError::Store)?;
    tx.execute(
        "INSERT INTO tasks(task_id,principal,status,created_at,updated_at,result_json) VALUES (?1,?2,'completed',?3,?3,?4)",
        params![task,principal,now,result],
    )?;
    tx.execute(
        "INSERT INTO intents(intent_id,task_id,principal,target,request_key,payload_hash,state,native_receipt,created_at,updated_at,retain_until) VALUES (?1,?2,?3,?4,?5,?6,'confirmed',?7,?8,?8,?9)",
        params![intent,task,principal,target,key,payload_hash,receipt,now,RETAIN_FOREVER],
    )?;
    Ok(())
}

pub(super) fn previous_result(
    db: &Connection,
    principal: &str,
    target: &str,
    key: &str,
) -> Result<Option<(String, String)>, RegistrationError> {
    let row: Option<(String, String, Option<String>, String)> = db.query_row(
        "SELECT i.payload_hash,i.state,t.result_json,t.principal FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.principal=?1 AND i.target=?2 AND i.request_key=?3",
        params![principal,target,key],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    ).optional()?;
    match row {
        None => Ok(None),
        Some((payload, state, Some(result), owner))
            if state == "confirmed" && owner == principal && result.len() <= 65536 =>
        {
            Ok(Some((payload, result)))
        }
        Some(_) => Err(RegistrationError::RequestKeyConflict),
    }
}

pub(super) fn scoped_address(
    db: &Connection,
    session: &SessionRef,
    instance: &InstanceRef,
    generation: &str,
) -> Result<SessionAddress, RegistrationError> {
    let native: Option<String> = db.query_row(
        "SELECT b.native_session_id FROM session_bindings b JOIN humanstop_sessions h ON h.session_ref=b.session_ref WHERE b.session_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND h.authority_generation=?4 AND EXISTS(SELECT 1 FROM humanstop_scopes s WHERE s.session_ref=b.session_ref AND s.scope_ref='global') AND EXISTS(SELECT 1 FROM humanstop_scopes s WHERE s.session_ref=b.session_ref AND s.scope_ref='session:'||b.session_ref)",
        params![session.0,instance.node.0,instance.instance_id,generation],
        |r| r.get(0),
    ).optional()?;
    let native_session_id = native
        .filter(|s| valid(s))
        .ok_or(RegistrationError::UnverifiedExistingSession)?;
    Ok(SessionAddress {
        instance: instance.clone(),
        native_session_id,
    })
}
