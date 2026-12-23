use super::*;
pub(super) fn read_observation(
    connection: &mut CodexConnection,
    target: &SessionAddress,
    deadline: Instant,
) -> Result<Option<RecoveryObservation>, ReadError> {
    let thread_id = target.native_session_id.as_str();
    let thread = read_thread(connection, thread_id, deadline)?;
    let Some(lineage) = thread_lineage(&thread, thread_id) else {
        return Ok(None);
    };
    let child = lineage != ThreadLineage::Root;
    let unloaded = thread["status"]["type"] == "notLoaded";
    if (!is_quiescent(&thread) && !is_interrupted_after_disconnect(&thread))
        || (child && !unloaded && !accepts_child_input(&thread))
    {
        return Ok(None);
    }
    let cwd = required_string(&thread, "cwd")
        .filter(|cwd| Path::new(cwd).is_absolute())
        .ok_or_else(|| ReadError("Codex recovery thread cwd is unavailable".into()))?;
    let provider = required_string(&thread, "modelProvider")
        .ok_or_else(|| ReadError("Codex recovery thread provider is unavailable".into()))?;
    let model = match thread.get("model") {
        None | Some(Value::Null) => None,
        Some(_) => Some(
            required_string(&thread, "model")
                .ok_or_else(|| ReadError("Codex recovery thread model is invalid".into()))?,
        ),
    };

    // thread/read also returns archived threads. Prove membership in the
    // non-archived native index by exact ID, independently of the profile default provider.
    if !is_unarchived(
        connection,
        thread_id,
        cwd,
        lineage,
        deadline,
        index_is_quiescent,
    )? {
        return Ok(None);
    }
    // The summary contains the original input. Inspect the tail of this turn
    // separately, since the summary can omit work after an async question.
    let response = read_rpc(
        connection,
        "thread/turns/list",
        json!({"threadId": thread_id, "limit": 1, "sortDirection": "desc", "itemsView": "summary"}),
        deadline,
    )?;
    let turns = response["data"]
        .as_array()
        .ok_or_else(|| ReadError("Codex recovery latest turn page is invalid".into()))?;
    let [turn] = turns.as_slice() else {
        return Ok(None);
    };
    let (Some(turn_id), Some(started_at_ms), Some(failure)) = (
        required_string(turn, "id"),
        turn["startedAt"]
            .as_u64()
            .filter(|ts| *ts > 0)
            .and_then(|ts| ts.checked_mul(1000)),
        recovery_failure(turn),
    ) else {
        return Ok(None);
    };
    capacity_route::observe(turn, provider, || {
        read_recovery_providers(connection, cwd, deadline)?
            .get(provider)
            .cloned()
    });
    let root_turn_id = match turn.get("rootTurnId") {
        None | Some(Value::Null) => None,
        Some(_) => {
            let Some(id) = required_string(turn, "rootTurnId") else {
                return Ok(None);
            };
            Some(id)
        }
    };
    // A native task_started event can identify work without a user item.
    // The current goal state says nothing about admission for that turn.
    let trigger = if !child
        && matches!(
            failure,
            RecoveryFailure::Throttled | RecoveryFailure::Overloaded | RecoveryFailure::Retryable
        ) {
        native_turn_trigger(connection.code_home(), &thread, turn_id)
    } else {
        None
    };
    let native_goal = trigger.as_deref() == Some("goal");
    let queue = read_rpc(
        connection,
        "thread/queue/list",
        json!({"threadId": thread_id, "limit": 1}),
        deadline,
    )?;
    let queued = queue["data"]
        .as_array()
        .ok_or_else(|| ReadError("Codex recovery native queue is unavailable".into()))?;
    if !queued.is_empty() || !absent_or_null(&queue, "nextCursor") {
        return Ok(None);
    }
    // Desktop can resume a failed task as a new root turn with no user item.
    // The indexed task_started event ties the continuation to this exact turn.
    let input_source = if trigger.as_deref() == Some("resume_interrupted_task") {
        TurnInput::Continuation
    } else {
        TurnInput::source(native_goal, root_turn_id, turn_id)
    };
    let input_item_id =
        match read_input_item(connection, thread_id, turn_id, turn, input_source, deadline)? {
            Some(id) => id,
            None if !child
                && turn["status"] == "failed"
                && turn["items"].as_array().is_some_and(Vec::is_empty) =>
            {
                let Some(id) = prior_retry_input(connection, &thread, turn, &response, deadline)?
                else {
                    return Ok(None);
                };
                id
            }
            None => return Ok(None),
        };
    let Some(ancestors) =
        read_ancestors(connection, target, lineage, turn_id, root_turn_id, deadline)?
    else {
        return Ok(None);
    };
    let last_work_at_ms = last_work::read_last_work(connection, &thread, turn, deadline)?;
    Ok(Some(RecoveryObservation {
        boundary: RecoveryBoundary {
            turn_id: turn_id.to_owned(),
            input_item_id,
            cwd: cwd.to_owned(),
            provider: provider.to_owned(),
            model: model.map(str::to_owned),
            started_at_ms,
            last_work_at_ms,
            failure,
            ancestors,
        },
        root_turn_id: root_turn_id.map(str::to_owned),
        unloaded,
        effort: turn["effort"]
            .as_str()
            .or_else(|| thread["reasoningEffort"].as_str())
            .map(str::to_owned),
    }))
}

pub(super) fn accepts_child_input(thread: &Value) -> bool {
    matches!(
        thread["status"]["type"].as_str(),
        Some("idle" | "systemError")
    ) && thread["canAcceptDirectInput"] == true
}

pub(super) fn is_quiescent(thread: &Value) -> bool {
    index_is_quiescent(thread)
        && (thread["status"]["type"] != "systemError" || thread["canAcceptDirectInput"] == true)
}

pub(super) fn is_interrupted_after_disconnect(thread: &Value) -> bool {
    thread["status"]["type"] == "active"
        && thread["status"]["activeFlags"]
            .as_array()
            .is_some_and(Vec::is_empty)
        && absent_or_null(thread, "activeTurnId")
        && thread["turns"]
            .as_array()
            .and_then(|turns| turns.last())
            .is_some_and(|turn| recovery_failure(turn) == Some(RecoveryFailure::Interrupted))
}

// The state-DB-only list omits canAcceptDirectInput on root threads.
// thread/read above supplies the live permission for a failed session.
pub(super) fn index_is_quiescent(thread: &Value) -> bool {
    let status = &thread["status"];
    matches!(
        status["type"].as_str(),
        Some("notLoaded" | "idle" | "systemError")
    ) && status
        .get("activeFlags")
        .is_none_or(|flags| flags.as_array().is_some_and(Vec::is_empty))
        && absent_or_null(thread, "activeTurnId")
        && matches!(
            thread.get("canAcceptDirectInput"),
            None | Some(Value::Null | Value::Bool(true))
        )
}

// The RPC summary omits the trigger. Read the indexed native task_started
// event for this exact thread and turn without loading the transcript.
pub(super) fn native_turn_trigger(home: &Path, thread: &Value, turn: &str) -> Option<String> {
    use rusqlite::{Connection, OpenFlags, params};
    use std::{
        fs::File,
        io::{BufRead, BufReader, Read, Seek, SeekFrom},
    };
    let id = required_string(thread, "id")?;
    let path = Path::new(thread["path"].as_str()?).canonicalize().ok()?;
    if !path.starts_with(home.join("sessions").canonicalize().ok()?)
        || !path
            .file_name()?
            .to_str()?
            .ends_with(&format!("-{id}.jsonl"))
    {
        return None;
    }
    let db = Connection::open_with_flags(
        home.join("thread_history_1.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    db.busy_timeout(Duration::from_millis(50)).ok()?;
    let offset: u64 = db.query_row(
        "SELECT rollout_byte_offset FROM thread_turns WHERE thread_id=?1 AND turn_id=?2 AND status='failed'",
        params![id,turn], |row| row.get(0),
    ).ok()?;
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut line = Vec::new();
    BufReader::new(file.take(16 * 1024))
        .read_until(b'\n', &mut line)
        .ok()?;
    let event: Value = serde_json::from_slice(&line).ok()?;
    let payload = &event["payload"];
    let attribution = &payload["turn_attribution"];
    if event["type"] != "event_msg"
        || payload["type"] != "task_started"
        || payload["turn_id"] != turn
        || attribution["turn_id"] != turn
    {
        return None;
    }
    required_string(attribution, "turn_trigger").map(str::to_owned)
}
