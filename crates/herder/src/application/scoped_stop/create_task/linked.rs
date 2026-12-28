use super::*;

/// A legacy aggregate sometimes omitted its child when the prompt ACK was
/// lost. Recover that relationship only from the unique durable create receipt
/// for this exact root and the original deterministic prompt identifiers.
/// Neither session recency nor a caller-supplied message ID establishes it.
pub(in crate::application::scoped_stop) fn linked_delivery(
    connection: &Connection,
    principal: &PrincipalId,
    record: &Record,
    generation: &str,
) -> Result<Option<String>, GateError> {
    let Some(session) = record.session_ref.as_deref() else {
        return Ok(None);
    };
    let native: Option<String> = connection.query_row(
        "SELECT b.native_session_id FROM session_bindings b JOIN humanstop_sessions s ON s.session_ref=b.session_ref \
         JOIN lineage l ON l.session_ref=b.session_ref WHERE b.session_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 \
         AND s.authority_generation=?4 AND l.creator_ref=?5 AND l.parent_ref IS NULL \
         AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=s.session_ref AND scope_ref='global') \
         AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=s.session_ref AND scope_ref='session:'||s.session_ref)",
        params![session, record.instance.node.0, record.instance.instance_id, generation, principal.0],
        |row| row.get(0),
    ).optional().map_err(|_| GateError::Store)?;
    let Some(native) = native else {
        return Ok(None);
    };
    let child = if let Some(child) = &record.delivery_task {
        child.clone()
    } else {
        let target = serde_json::to_string(&record.instance).map_err(|_| GateError::Store)?;
        let mut statement = connection.prepare(
            "SELECT i.request_key,i.native_receipt FROM intents i JOIN tasks t ON t.task_id=i.task_id \
             WHERE i.principal=?1 AND t.principal=?1 AND i.target=?2 AND i.state IN ('admitted','confirmed') \
             AND json_extract(CASE WHEN json_valid(i.native_receipt) THEN i.native_receipt ELSE '{}' END,'$.session_ref')=?3 LIMIT 2",
        ).map_err(|_| GateError::Store)?;
        let receipts: Vec<(String, String)> = statement
            .query_map(params![principal.0, target, session], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(|_| GateError::Store)?
            .collect::<rusqlite::Result<_>>()
            .map_err(|_| GateError::Store)?;
        if receipts.len() != 1 {
            return Ok(None);
        }
        let (key, raw) = &receipts[0];
        let receipt: super::super::create_recovery::Receipt = match serde_json::from_str(raw) {
            Ok(value) => value,
            Err(_) => return Ok(None),
        };
        if receipt.version != 1
            || receipt.request_key != *key
            || receipt.instance != record.instance
            || receipt.native_session_id != native
            || receipt.session_ref != session
            || receipt.parent_ref.is_some()
            || key.is_empty()
            || key.len() > 4096
        {
            return Ok(None);
        }
        let (delivery_key, intent, child) =
            super::super::create_prompt::delivery_identifiers(principal, &record.instance, key)?;
        let exact: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM intents WHERE intent_id=?1 AND task_id=?2 AND principal=?3 AND target=?4 AND request_key=?5)",
            params![intent, child, principal.0, session, delivery_key], |row| row.get(0),
        ).map_err(|_| GateError::Store)?;
        if !exact {
            return Ok(None);
        }
        child
    };
    let exact: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.task_id=?1 AND i.principal=?2 AND t.principal=?2 AND i.target=?3)",
        params![child, principal.0, session], |row| row.get(0),
    ).map_err(|_| GateError::Store)?;
    Ok(exact.then_some(child))
}
pub(in crate::application::scoped_stop) fn recover_root_session(
    connection: &Connection,
    principal: &PrincipalId,
    record: &Record,
    generation: &str,
) -> Result<Option<String>, GateError> {
    let (Some(intent), Some(payload)) = (&record.root_intent_id, &record.payload_hash) else {
        return Ok(None);
    };
    let target = serde_json::to_string(&record.instance).map_err(|_| GateError::Store)?;
    let row: Option<(String, String)> = connection
        .query_row(
            "SELECT request_key,native_receipt FROM intents WHERE intent_id=?1 AND principal=?2 AND target=?3
         AND payload_hash=?4 AND state IN ('admitted','confirmed') AND native_receipt IS NOT NULL",
            params![intent, principal.0, target, payload],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| GateError::Store)?;
    let Some((request_key, raw)) = row else {
        return Ok(None);
    };
    let receipt: super::super::create_recovery::Receipt =
        serde_json::from_str(&raw).map_err(|_| GateError::Store)?;
    if receipt.version != 1
        || receipt.instance != record.instance
        || receipt.request_key != request_key
        || request_key.is_empty()
        || receipt.parent_ref.is_some()
    {
        return Ok(None);
    }
    let valid: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_bindings b JOIN humanstop_sessions s ON s.session_ref=b.session_ref
         JOIN lineage l ON l.session_ref=b.session_ref WHERE b.session_ref=?1 AND b.node_ref=?2
         AND b.instance_id=?3 AND b.native_session_id=?4 AND s.authority_generation=?5
          AND l.creator_ref=?6 AND l.parent_ref IS NULL
          AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=b.session_ref AND scope_ref='global')
          AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=b.session_ref AND scope_ref='session:'||b.session_ref))",
        params![receipt.session_ref, record.instance.node.0, record.instance.instance_id,
            receipt.native_session_id, generation, principal.0],
        |row| row.get(0),
    ).map_err(|_| GateError::Store)?;
    Ok(valid.then_some(receipt.session_ref))
}
pub(in crate::application::scoped_stop) fn confirmed_child_matches(
    connection: &Connection,
    principal: &PrincipalId,
    child: &str,
    session: &str,
    expected: &Value,
) -> Result<bool, GateError> {
    let row: Option<(String, String, String, String, String, String)> = connection.query_row(
        "SELECT i.intent_id,i.request_key,t.result_json,b.node_ref,b.instance_id,b.native_session_id \
         FROM intents i JOIN tasks t ON t.task_id=i.task_id JOIN session_bindings b ON b.session_ref=i.target \
         WHERE i.task_id=?1 AND i.principal=?2 AND t.principal=?2 AND i.target=?3 AND i.state='confirmed' AND t.status='completed'",
        params![child, principal.0, session], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
    ).optional().map_err(|_| GateError::Store)?;
    let Some((intent, key, raw, node, instance, native)) = row else {
        return Ok(false);
    };
    if serde_json::from_str::<Value>(&raw).ok().as_ref() != Some(expected) {
        return Ok(false);
    }
    let address = SessionAddress {
        instance: InstanceRef {
            node: NodeRef(node),
            instance_id: instance,
        },
        native_session_id: native,
    };
    let binding = ReceiptBinding {
        intent_id: &intent,
        principal: &principal.0,
        target_ref: session,
        request_key: &key,
        address: &address,
    };
    Ok(
        matches!(load_native_receipt(connection, &binding).map_err(|_| GateError::Store)?, StoredReceipt::Found(receipt)
        if expected.pointer("/structuredContent/native_receipt_id").and_then(Value::as_str) == Some(receipt.native_id.as_str())),
    )
}
