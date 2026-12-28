use super::*;
pub(super) fn index_turn_summary(
    thread_id: &str,
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut request: impl FnMut(&str, Value, Duration) -> Result<Value, CodexReadError>,
) -> Result<Value, CodexReadError> {
    let remaining = deadline
        .checked_duration_since(now())
        .filter(|value| !value.is_zero())
        .ok_or(CodexReadError::ReceiptDeadline)?;
    let turns = request(
        "thread/turns/list",
        json!({
            "threadId":thread_id,"cursor":null,"limit":100,"sortDirection":"desc","itemsView":"summary"
        }),
        remaining,
    )?;
    if now() >= deadline {
        return Err(CodexReadError::ReceiptDeadline);
    }
    let data = turns["data"].as_array().ok_or_else(|| {
        CodexReadError::InvalidThreadList("thread/turns/list omitted data".into())
    })?;
    Ok(json!({"id":thread_id,"turns":oldest_first(data)}))
}

/// `thread/turns/list` pages newest first; a thread reads oldest first.
pub fn oldest_first(newest_first: &[Value]) -> Vec<Value> {
    newest_first.iter().rev().cloned().collect()
}

pub(in crate::adapters::codex) fn receipt_time_left(deadline: Instant) -> Result<Duration, CodexReadError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
        .ok_or(CodexReadError::ReceiptDeadline)
}

pub(super) fn open_connection(
    instance: &CodexInstance,
    timeout: Duration,
    deadline: Option<Instant>,
) -> Result<CodexConnection, CodexReadError> {
    if let Some(deadline) = deadline {
        receipt_time_left(deadline)?;
    }
    let expected_profile =
        fs::canonicalize(&instance.code_home).map_err(CodexReadError::ProfilePath)?;
    let mut connection = CodexConnection::open_with_deadline(instance.clone(), deadline)?;
    let initialized = connection.request(
        "initialize",
        json!({
            "clientInfo": {
                "name": "agent-herder-native",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {"experimentalApi": true},
        }),
        match deadline {
            Some(deadline) => receipt_time_left(deadline)?,
            None => timeout,
        },
    )?;
    let observed = initialized
        .get("codexHome")
        .and_then(Value::as_str)
        .ok_or_else(|| CodexReadError::InvalidThreadList("initialize omitted codexHome".into()))?;
    if *observed != expected_profile {
        return Err(CodexReadError::ProfileMismatch {
            expected: expected_profile,
            observed: observed.to_owned(),
        });
    }
    connection.notify_with_deadline("initialized", json!({}), deadline)?;
    Ok(connection)
}

pub(super) fn is_stale_history_lineage(error: &RpcError) -> bool {
    matches!(
        error,
        RpcError::Remote { message, .. }
            if message.contains("invalid paginated history lineage")
    )
}


pub(super) fn optional_cursor(result: &Value, name: &str) -> Result<Option<String>, CodexReadError> {
    match result.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(cursor)) => Ok(Some(cursor.clone())),
        Some(_) => Err(CodexReadError::InvalidThreadList(format!(
            "{name} must be a string or null"
        ))),
    }
}
