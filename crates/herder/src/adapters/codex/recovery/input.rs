use super::*;
pub(super) fn prior_retry_input(
    connection: &mut CodexConnection,
    thread: &Value,
    turn: &Value,
    page: &Value,
    deadline: Instant,
) -> Result<Option<String>, ReadError> {
    let Some(thread_id) = required_string(thread, "id") else {
        return Ok(None);
    };
    let mut current = turn.clone();
    let mut cursor = page["nextCursor"].clone();
    let mut seen = HashSet::new();
    loop {
        let Some(id) = required_string(&current, "id") else {
            return Ok(None);
        };
        if !current["items"].as_array().is_some_and(Vec::is_empty)
            || native_turn_trigger(connection.code_home(), thread, id).as_deref()
                != Some("resume_interrupted_task")
            || !cursor.as_str().is_some_and(|s| seen.insert(s.to_owned()))
        {
            return Ok(None);
        }
        let tail = read_rpc(
            connection,
            "thread/items/list",
            json!({"threadId":thread_id,"turnId":id,"sortDirection":"desc","limit":1}),
            deadline,
        )?;
        if !tail["data"].as_array().is_some_and(Vec::is_empty)
            || tail.get("nextCursor") != Some(&Value::Null)
        {
            return Ok(None);
        }
        let previous = read_rpc(
            connection,
            "thread/turns/list",
            json!({"threadId":thread_id,"limit":1,
            "sortDirection":"desc","cursor":cursor,"itemsView":"summary"}),
            deadline,
        )?;
        let Some([prior]) = previous["data"].as_array().map(Vec::as_slice) else {
            return Ok(None);
        };
        let Some(prior_id) = required_string(prior, "id") else {
            return Ok(None);
        };
        if prior_id == id
            || prior["status"] != "failed"
            || recovery_failure(prior).is_none()
            || prior["completedAt"]
                .as_u64()
                .zip(current["startedAt"].as_u64())
                .is_none_or(|(a, b)| a > b)
        {
            return Ok(None);
        }
        if let Some(anchor) = read_input_item(
            connection,
            thread_id,
            prior_id,
            prior,
            TurnInput::source(false, required_string(prior, "rootTurnId"), prior_id),
            deadline,
        )? {
            return Ok(Some(anchor));
        }
        current = prior.clone();
        cursor = previous["nextCursor"].clone();
    }
}

pub(super) enum RecoveryTail<'a> {
    Earlier,
    Hold,
    Continue(&'a str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TurnInput {
    User,
    Continuation,
    Goal,
}

impl TurnInput {
    pub(super) fn source(native_goal: bool, root: Option<&str>, turn: &str) -> Self {
        if native_goal {
            Self::Goal
        } else if root.is_some_and(|id| id != turn) {
            Self::Continuation
        } else {
            Self::User
        }
    }
}

pub(super) fn tail_item<'a>(item: &'a Value, user: Option<&'a str>, continuation: bool) -> RecoveryTail<'a> {
    let (Some(kind), Some(id)) = (required_string(item, "type"), required_string(item, "id"))
    else {
        return RecoveryTail::Hold;
    };
    if kind == "userMessage" {
        return if user == Some(id) {
            RecoveryTail::Continue(id)
        } else {
            RecoveryTail::Hold
        };
    }
    if kind != "agentMessage" {
        return RecoveryTail::Earlier;
    }
    if !absent_or_null(item, "questions")
        && !item["questions"].as_array().is_some_and(Vec::is_empty)
    {
        return RecoveryTail::Hold;
    }
    match item["phase"].as_str() {
        Some("final_answer") if item["delivery"] == "async" => RecoveryTail::Earlier,
        Some("commentary" | "partial_answer") => {
            if item["text"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
                && let Some(anchor) = user.or(continuation.then_some(id))
            {
                return RecoveryTail::Continue(anchor);
            }
            RecoveryTail::Earlier
        }
        _ => RecoveryTail::Hold,
    }
}

pub(super) fn read_input_item(
    connection: &mut CodexConnection,
    thread_id: &str,
    turn_id: &str,
    turn: &Value,
    source: TurnInput,
    deadline: Instant,
) -> Result<Option<String>, ReadError> {
    let Some(items) = turn["items"]
        .as_array()
        .filter(|_| turn["itemsView"] == "summary")
    else {
        return Ok(None);
    };
    // An inline final answer is terminal. Desktop also renders asynchronous
    // notices as final answers while the same turn is still running.
    if items.iter().any(|item| {
        item["type"] == "agentMessage"
            && item["phase"] == "final_answer"
            && item["delivery"] != "async"
    }) {
        return Ok(None);
    }
    let mut users = items.iter().filter(|item| item["type"] == "userMessage");
    let user = users.next().and_then(|item| required_string(item, "id"));
    if users.next().is_some() || (user.is_none() && source == TurnInput::User) {
        return Ok(None);
    }
    // With no user item, the native goal invocation itself identifies the
    // work. Still inspect the tail for a final answer or an open question.
    let goal_anchor = (source == TurnInput::Goal && user.is_none()).then_some(turn_id);
    let mut cursor = None::<String>;
    let mut seen = HashSet::new();
    loop {
        let page = read_rpc(
            connection,
            "thread/items/list",
            json!({
                "threadId":thread_id, "turnId":turn_id, "cursor":cursor, "sortDirection":"desc",
                "limit":RECOVERY_ITEM_PAGE_SIZE, "deferOutput":{"commandExecution":true,"mcpToolCall":true},
            }),
            deadline,
        )?;
        let rows = page["data"]
            .as_array()
            .filter(|rows| rows.len() <= RECOVERY_ITEM_PAGE_SIZE)
            .ok_or_else(|| ReadError("Codex recovery item page is invalid".into()))?;
        for row in rows {
            if row["turnId"] != turn_id {
                return Ok(None);
            }
            match tail_item(
                &row["item"],
                user.or(goal_anchor),
                source == TurnInput::Continuation,
            ) {
                RecoveryTail::Hold => return Ok(None),
                RecoveryTail::Continue(id) => return Ok(Some(id.to_owned())),
                RecoveryTail::Earlier => {}
            }
        }
        if page.get("nextCursor") == Some(&Value::Null) {
            return Ok(goal_anchor.map(str::to_owned));
        }
        let next = required_string(&page, "nextCursor")
            .filter(|next| !rows.is_empty() && seen.insert((*next).to_owned()))
            .ok_or_else(|| ReadError("Codex recovery item cursor is invalid".into()))?;
        cursor = Some(next.to_owned());
    }
}
