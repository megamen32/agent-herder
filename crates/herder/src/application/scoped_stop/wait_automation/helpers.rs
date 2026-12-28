use super::*;

pub(super) fn reject_cycle(
    locked: &[wait_sources::LockedSource],
    principal: &str,
    target: &str,
    dependencies: &[String],
) -> Result<()> {
    let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for held in locked {
        for (_, raw) in held
            .writer
            .list_settings(&WaitAutomationApplication::scope(principal), "rule:")
            .map_err(|_| "dependency_graph_unavailable")?
        {
            let rule = WaitAutomationApplication::decode_rule(&raw, principal, None)?;
            let catalog::AutomationRule::SessionCompletion {
                dependencies: refs, ..
            } = &rule.rule
            else {
                continue;
            };
            let state = WaitAutomationApplication::read_state_locked(&held.writer, &rule);
            let pending = match state {
                Ok((_, state)) if state.settled() => Vec::new(),
                Ok((_, state)) => refs
                    .iter()
                    .filter(|r| !state.completed_dependencies.contains_key(*r))
                    .cloned()
                    .collect(),
                Err("wait_state_missing") => refs.clone(),
                Err(_) => return Err("dependency_graph_unavailable"),
            };
            graph.entry(rule.session_ref).or_default().extend(pending);
        }
    }
    let mut pending = dependencies.to_vec();
    let mut seen = HashSet::new();
    while let Some(session) = pending.pop() {
        if session == target {
            return Err("wait_dependency_cycle");
        }
        if seen.insert(session.clone())
            && let Some(next) = graph.get(&session)
        {
            pending.extend(next.iter().cloned());
        }
    }
    Ok(())
}

pub(super) fn now_ms() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "clock_unavailable")?
        .as_millis()
        .try_into()
        .map_err(|_| "clock_unavailable")
}
pub(super) fn utc_millis(ms: u64) -> Result<String> {
    let value: i64 = ms.try_into().map_err(|_| "invalid_timer")?;
    let t = DateTime::<Utc>::from_timestamp_millis(value).ok_or("invalid_timer")?;
    use chrono::Datelike;
    if !(1970..=9999).contains(&t.year()) {
        return Err("invalid_timer");
    }
    Ok(t.to_rfc3339_opts(SecondsFormat::Millis, true))
}
pub(in super::super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parse a five-field cron expression in UTC minute resolution.
pub(super) fn error(code: &str) -> CallToolResult {
    CallToolResult::structured_error(json!({"code":code,"effect":"none"}))
}
