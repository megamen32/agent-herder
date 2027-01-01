use super::*;

/// Keep the cutoff from both sides of a change, without depending on which sessions were scanned.
/// The boundary itself remains inclusive; fresh human work can make the same session eligible.
pub fn preserve_recovery_cutoff(mut file: File, previous_minutes: u64, now_ms: u64) -> File {
    if previous_minutes != file.recover_within_minutes {
        let tighter = previous_minutes.min(file.recover_within_minutes);
        let cutoff = now_ms.checked_sub(tighter.saturating_mul(60_000));
        file.recovery_not_before_ms = file.recovery_not_before_ms.max(cutoff);
    }
    file
}

pub fn set_global(mut file: File, options: &GlobalOptions) -> File {
    if let Some(value) = options.enabled {
        file.enabled = value;
    }
    if let Some(value) = options.wait_for_quota {
        file.wait_for_quota = value;
    }
    if let Some(value) = options.fallback_for_quota {
        file.fallback_for_quota = value;
    }
    if let Some(value) = options.recover_within_minutes {
        file.recover_within_minutes = value;
    }
    file
}
pub fn set_runtime(mut file: File, runtime: &Runtime) -> File {
    file.enabled = runtime.enabled;
    if let Some(value) = runtime.wait_for_quota {
        file.wait_for_quota = value;
    }
    if let Some(value) = runtime.fallback_for_quota {
        file.fallback_for_quota = value;
    }
    file.pin_active_sessions = runtime.pin_active_sessions;
    file.rollover_expired_cache = runtime.rollover_expired_cache;
    file.move_pinned_on_rollover = runtime.move_pinned_on_rollover;
    file.inventory_window_hours = runtime.inventory_window_hours;
    file.evidence_message_count = runtime.evidence_message_count;
    if let Some(value) = runtime.recover_on_failure {
        file.recover_on_failure = value;
    }
    if let Some(value) = runtime.recover_on_disconnect {
        file.recover_on_disconnect = value;
    }
    if let Some(value) = runtime.recover_within_minutes {
        file.recover_within_minutes = value;
    }
    file.watchdog_enabled = runtime.watchdog_enabled;
    file.watchdog_interval_seconds = runtime.watchdog_interval_seconds;
    file.stalled_turn_minutes = runtime.stalled_turn_minutes;
    file.judge_model = runtime.judge_model.clone();
    file.autopilot_judge_model = runtime.autopilot_judge_model.clone();
    file
}
pub fn set_harness(
    mut file: File,
    harness_raw: &str,
    change: &Change,
    now: &str,
) -> Result<File, Failure> {
    let harness = known_harness(harness_raw)?;
    if let Some(enabled) = change.enabled {
        let row = HarnessRow {
            harness: harness.into(),
            enabled,
            updated_at: now.into(),
        };
        upsert(&mut file.harnesses, |r| r.harness == harness, row);
    }
    if let Some(wait) = change.wait {
        ensure_fallback_allowed(harness, change.fallback)?;
        match wait {
            None => file
                .wait_for_quota_harnesses
                .retain(|r| r.harness != harness),
            Some(wait_for_quota) => {
                let existing = file
                    .wait_for_quota_harnesses
                    .iter()
                    .find(|r| r.harness == harness)
                    .map(|r| r.fallback_for_quota);
                let fallback_for_quota = change
                    .fallback
                    .or(existing)
                    .unwrap_or(file.fallback_for_quota);
                let row = QuotaHarnessRow {
                    harness: harness.into(),
                    wait_for_quota,
                    fallback_for_quota,
                    updated_at: now.into(),
                };
                upsert(
                    &mut file.wait_for_quota_harnesses,
                    |r| r.harness == harness,
                    row,
                );
            }
        }
    }
    Ok(file)
}
pub fn set_session(
    mut file: File,
    target: &Target,
    change: &Change,
    now: &str,
) -> Result<File, Failure> {
    if let Some(enabled) = change.enabled {
        let row = SessionRow {
            harness: target.harness.into(),
            session_id: target.session_id.clone(),
            cwd: target.cwd.clone(),
            enabled,
            updated_at: now.into(),
        };
        upsert(&mut file.sessions, |r| same_session(r, target), row);
    }
    if let Some(wait) = change.wait {
        ensure_fallback_allowed(target.harness, change.fallback)?;
        match wait {
            None => file
                .wait_for_quota_sessions
                .retain(|r| !same_quota_session(r, target)),
            Some(wait_for_quota) => {
                let existing = file
                    .wait_for_quota_sessions
                    .iter()
                    .find(|r| same_quota_session(r, target))
                    .map(|r| r.fallback_for_quota);
                let by_harness = file
                    .wait_for_quota_harnesses
                    .iter()
                    .find(|r| r.harness == target.harness)
                    .map(|r| r.fallback_for_quota);
                let fallback_for_quota = change
                    .fallback
                    .or(existing)
                    .or(by_harness)
                    .unwrap_or(file.fallback_for_quota);
                let row = QuotaSessionRow {
                    harness: target.harness.into(),
                    session_id: target.session_id.clone(),
                    cwd: target.cwd.clone(),
                    wait_for_quota,
                    fallback_for_quota,
                    updated_at: now.into(),
                };
                upsert(
                    &mut file.wait_for_quota_sessions,
                    |r| same_quota_session(r, target),
                    row,
                );
            }
        }
    }
    Ok(file)
}
/// Removes every override of the session, whatever cwd it was recorded under.
pub fn delete_session(mut file: File, target: &Target) -> File {
    let same = |harness: &str, session_id: &str| {
        harness == target.harness && session_id == target.session_id
    };
    file.sessions.retain(|r| !same(&r.harness, &r.session_id));
    file.wait_for_quota_sessions
        .retain(|r| !same(&r.harness, &r.session_id));
    file
}
fn ensure_fallback_allowed(harness: &str, fallback: Option<bool>) -> Result<(), Failure> {
    if harness == "codex" && fallback == Some(true) {
        return Err(invalid(CODEX_ORIGINAL_ONLY));
    }
    Ok(())
}
fn same_session(row: &SessionRow, target: &Target) -> bool {
    row.harness == target.harness
        && row.session_id == target.session_id
        && same_cwd(&row.cwd, &target.cwd)
}
fn same_quota_session(row: &QuotaSessionRow, target: &Target) -> bool {
    row.harness == target.harness
        && row.session_id == target.session_id
        && same_cwd(&row.cwd, &target.cwd)
}
fn upsert<T>(rows: &mut Vec<T>, same: impl Fn(&T) -> bool, row: T) {
    match rows.iter().position(same) {
        Some(index) => rows[index] = row,
        None => rows.push(row),
    }
}
