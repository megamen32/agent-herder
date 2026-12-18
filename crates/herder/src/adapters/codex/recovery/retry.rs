use super::*;
pub(super) fn recheck_same_route_retry(
    connection: &mut CodexConnection,
    target: &SessionAddress,
    boundary: &RecoveryBoundary,
    deadline: Instant,
) -> SameRouteRetry {
    let overload = boundary.failure == RecoveryFailure::Overloaded;
    let Ok(page) = read_rpc(
        connection,
        "thread/turns/list",
        json!({"threadId": target.native_session_id, "limit": if overload { 6 } else { 1 }, "sortDirection": "desc", "itemsView": "summary"}),
        deadline,
    ) else {
        return SameRouteRetry::Hold;
    };
    let Some(turns) = page["data"].as_array() else {
        return SameRouteRetry::Hold;
    };
    let Some(turn) = turns.first() else {
        return SameRouteRetry::Hold;
    };
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return SameRouteRetry::Hold;
    };
    let retry = retry_after_throttle(turn, boundary, now.as_secs());
    if overload {
        if retry != SameRouteRetry::Ready
            || recovery_failure(turn) != Some(RecoveryFailure::Overloaded)
        {
            return SameRouteRetry::Hold;
        }
        let mut delay = 30u64;
        for pair in turns.windows(2).take(5) {
            if recovery_failure(&pair[1]) != Some(RecoveryFailure::Overloaded) {
                break;
            }
            let Some(id) = required_string(&pair[0], "id") else {
                return SameRouteRetry::Hold;
            };
            let Ok(users) =
                receipt::user_items(connection, &target.native_session_id, id, 2, deadline)
            else {
                return SameRouteRetry::Hold;
            };
            if !matches!(users.as_slice(), [user] if user["clientId"].as_str().is_some_and(receipt::staged_recovery_key))
            {
                break;
            }
            delay = (delay * 2).min(600);
        }
        return if turn["completedAt"]
            .as_u64()
            .and_then(|end| now.as_secs().checked_sub(end))
            .is_some_and(|age| age >= delay)
        {
            SameRouteRetry::Ready
        } else {
            SameRouteRetry::Hold
        };
    }
    if !matches!(retry, SameRouteRetry::Ready) {
        return retry;
    }
    let Some(providers) = read_recovery_providers(connection, &boundary.cwd, deadline) else {
        return SameRouteRetry::Hold;
    };
    let provider = &providers[&boundary.provider];
    if provider["wire_api"] != "responses" {
        return SameRouteRetry::Hold;
    }
    match provider.get("requires_openai_auth") {
        None | Some(Value::Null | Value::Bool(false)) => retry,
        // Codex can use its login to authenticate to an explicit custom proxy.
        // A default endpoint or an alias of the official service still needs its quota gate.
        Some(Value::Bool(true)) if explicit_responses_proxy(provider) => retry,
        _ => SameRouteRetry::Hold,
    }
}

pub(super) fn explicit_responses_proxy(provider: &Value) -> bool {
    required_string(provider, "base_url")
        .and_then(|endpoint| reqwest::Url::parse(endpoint).ok())
        .is_some_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.host_str().is_some_and(|host| {
                    let host = host.trim_end_matches('.');
                    !["openai.com", "chatgpt.com"].iter().any(|domain| {
                        host == *domain
                            || host
                                .strip_suffix(*domain)
                                .is_some_and(|prefix| prefix.ends_with('.'))
                    })
                })
        })
}

pub(super) fn retry_after_throttle(turn: &Value, boundary: &RecoveryBoundary, now: u64) -> SameRouteRetry {
    if turn["id"] != boundary.turn_id
        || turn["startedAt"].as_u64().and_then(|s| s.checked_mul(1000))
            != Some(boundary.started_at_ms)
        || !matches!(
            recovery_failure(turn),
            Some(RecoveryFailure::Throttled | RecoveryFailure::Overloaded)
        )
    {
        return SameRouteRetry::Hold;
    }
    let info = turn["error"]
        .get("codexErrorInfo")
        .or_else(|| turn["error"].get("codex_error_info"))
        .unwrap_or(&Value::Null);
    let age = turn["completedAt"]
        .as_u64()
        .and_then(|end| now.checked_sub(end));
    let capacity = matches!(
        info.as_str(),
        Some("serverOverloaded" | "server_overloaded")
    );
    if (capacity || is_retry_limit(info))
        && boundary.model.as_deref().is_some_and(bounded_model_id)
        && age.is_some_and(|age| age >= RETRY_429_COOLDOWN.as_secs())
    {
        SameRouteRetry::Ready
    } else {
        SameRouteRetry::Hold
    }
}

pub(super) fn is_retry_limit(info: &Value) -> bool {
    info.get("responseTooManyFailedAttempts").is_some()
        || info.get("response_too_many_failed_attempts").is_some()
}
