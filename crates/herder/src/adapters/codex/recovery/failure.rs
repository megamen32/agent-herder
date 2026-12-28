use super::*;
pub(super) fn recovery_failure(turn: &Value) -> Option<RecoveryFailure> {
    if ["abortReason", "stopReason", "interruptReason", "reason"]
        .into_iter()
        .any(|field| matches!(turn[field].as_str(), Some("user" | "replaced")))
    {
        return None;
    }
    match turn["status"].as_str()? {
        // Completion timing alone has no actor attribution.
        "interrupted" if absent_or_null(turn, "error") => Some(RecoveryFailure::Interrupted),
        "failed" | "interrupted" => {
            if !absent_or_null(turn, "completedAt")
                && turn["completedAt"]
                    .as_u64()
                    .zip(turn["startedAt"].as_u64())
                    .is_none_or(|(end, start)| end < start)
            {
                return None;
            }
            // The exact native turn and its input establish unfinished work.
            // Error typing only selects the applicable quota or cooldown policy.
            Some(classify_terminal_error(
                turn["error"]
                    .get("codexErrorInfo")
                    .or_else(|| turn["error"].get("codex_error_info"))
                    .unwrap_or(&Value::Null),
            ))
        }
        _ => None,
    }
}

pub(super) fn classify_terminal_error(info: &Value) -> RecoveryFailure {
    if matches!(
        info.as_str(),
        Some("usageLimitExceeded" | "rateLimitExceeded")
    ) {
        return RecoveryFailure::Quota;
    }
    let http_status = |details: &Value| {
        details
            .get("httpStatusCode")
            .or_else(|| details.get("http_status_code"))
            .and_then(Value::as_u64)
    };
    let variant = info.as_object().filter(|variants| variants.len() == 1);
    let retry_limit = variant.and_then(|variants| {
        variants
            .get("responseTooManyFailedAttempts")
            .or_else(|| variants.get("response_too_many_failed_attempts"))
    });
    let refused = variant
        .and_then(|variants| variants.values().next())
        .is_some_and(|details| refused_status(http_status(details)));
    if matches!(
        info.as_str(),
        Some("serverOverloaded" | "server_overloaded")
    ) {
        return RecoveryFailure::Overloaded;
    }
    if refused || info == "unauthorized" {
        return RecoveryFailure::Refused;
    }
    if retry_limit.and_then(http_status) == Some(429) {
        return RecoveryFailure::Throttled;
    }
    RecoveryFailure::Retryable
}

pub(super) fn read_openai_quota(
    connection: &mut CodexConnection,
    reserve: u8,
    cwd: Option<&str>,
    deadline: Instant,
) -> Option<bool> {
    // Account rate limits use the app-server's backend. Check both its
    // default transport and the target workspace's transport when available.
    for cwd in [None].into_iter().chain(cwd.map(Some)) {
        let reply = read_rpc(
            connection,
            "config/read",
            json!({"cwd": cwd, "includeLayers": false}),
            deadline,
        )
        .ok()?;
        let config = reply["config"].as_object()?;
        if config
            .get("model_provider")
            .is_some_and(|value| !value.is_null() && value != "openai")
            || config
                .get("openai_base_url")
                .is_some_and(|value| !value.is_null())
            || config.get("chatgpt_base_url").is_some_and(|value| {
                !value.is_null()
                    && !matches!(
                        value.as_str(),
                        Some(
                            "https://chatgpt.com/backend-api" | "https://chatgpt.com/backend-api/"
                        )
                    )
            })
        {
            return None;
        }
    }
    let account = read_rpc(
        connection,
        "account/read",
        json!({"refreshToken": false}),
        deadline,
    )
    .ok()?;
    if account["account"]["type"] != "chatgpt" || account["requiresOpenaiAuth"] != true {
        return None;
    }
    let snapshot = read_rpc(connection, "account/rateLimits/read", json!({}), deadline).ok()?;
    let now_seconds = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    quota_decision(&snapshot, reserve, now_seconds)
}

pub(super) fn quota_decision(snapshot: &Value, reserve: u8, now_seconds: u64) -> Option<bool> {
    let bucket = match snapshot.get("rateLimitsByLimitId") {
        None | Some(Value::Null) => &snapshot["rateLimits"],
        Some(Value::Object(buckets)) if buckets.is_empty() => &snapshot["rateLimits"],
        Some(Value::Object(buckets)) => buckets.get("codex")?,
        _ => return None,
    };
    if !bucket.is_object() || (!absent_or_null(bucket, "limitId") && bucket["limitId"] != "codex") {
        return None;
    }
    if bucket["spendControlReached"] == true
        || matches!(
            bucket["rateLimitReachedType"].as_str(),
            Some(
                "rate_limit_reached"
                    | "workspace_owner_credits_depleted"
                    | "workspace_member_credits_depleted"
                    | "workspace_owner_usage_limit_reached"
                    | "workspace_member_usage_limit_reached"
            )
        )
    {
        return Some(false);
    }
    let mut has_window = false;
    let mut unknown = !absent_or_null(bucket, "rateLimitReachedType")
        || !matches!(
            bucket.get("spendControlReached"),
            None | Some(Value::Null | Value::Bool(false))
        );
    for field in ["primary", "secondary", "individualLimit"] {
        if absent_or_null(bucket, field) {
            continue;
        }
        let window = &bucket[field];
        let remaining = if field == "individualLimit" {
            window["remainingPercent"]
                .as_u64()
                .filter(|pct| *pct <= 100)
        } else {
            window["usedPercent"]
                .as_u64()
                .filter(|pct| *pct <= 100)
                .map(|pct| 100 - pct)
        };
        let fresh = absent_or_null(window, "resetsAt")
            || window["resetsAt"]
                .as_u64()
                .is_some_and(|reset| reset > now_seconds);
        match remaining.filter(|_| fresh) {
            Some(remaining) if remaining <= u64::from(reserve) => return Some(false),
            Some(_) => has_window |= field != "individualLimit",
            None => unknown = true,
        }
    }
    (has_window && !unknown).then_some(true)
}
