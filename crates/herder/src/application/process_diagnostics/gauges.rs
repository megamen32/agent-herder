use super::*;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotGauges {
    pub scope: String,
    pub sample_limit: usize,
    pub returned_items: usize,
    pub sampled: usize,
    pub unavailable: usize,
    pub truncated: bool,
    pub complete: bool,
    pub confirmed_live: usize,
    pub unknown: usize,
    pub terminal: usize,
    pub prepared: usize,
    pub finalization_pending: usize,
    pub expired_claims: usize,
    pub resource_joins_incomplete: usize,
    pub latest_renewal_failed: usize,
    pub waits_pending: usize,
    pub waits_ready: usize,
    pub waits_confirmed: usize,
    pub delivery_unknown: usize,
    pub delivery_admitted: usize,
    pub delivery_state_unavailable: usize,
    pub oldest_pending_created_at_unix_ms: Option<u64>,
    pub oldest_pending_age_ms: Option<u64>,
    pub oldest_pending_complete: bool,
    pub lifetime_delivery_admitted: Option<u64>,
    pub lifetime_delivery_deduplicated: Option<u64>,
    pub renewal_samples_with_evidence: usize,
    pub recorded_renewal_attempts: Option<u64>,
    /// Historical totals cannot be recovered from best-effort observations.
    pub lifetime_renewal_attempts: Option<u64>,
}

/// Derive bounded gauges solely from the Get/List projections already returned.
/// This helper never enumerates storage or opens an execution/resource file.
pub fn list_gauges(items: &[serde_json::Value], source_complete: bool) -> SnapshotGauges {
    let mut out = SnapshotGauges {
        scope: "returned_process_automation_list".into(),
        sample_limit: MAX_DIAGNOSTIC_SAMPLES,
        returned_items: items.len(),
        sampled: 0,
        unavailable: 0,
        truncated: items.len() > MAX_DIAGNOSTIC_SAMPLES,
        complete: false,
        confirmed_live: 0,
        unknown: 0,
        terminal: 0,
        prepared: 0,
        finalization_pending: 0,
        expired_claims: 0,
        resource_joins_incomplete: 0,
        latest_renewal_failed: 0,
        renewal_samples_with_evidence: 0,
        waits_pending: 0,
        waits_ready: 0,
        waits_confirmed: 0,
        delivery_unknown: 0,
        delivery_admitted: 0,
        delivery_state_unavailable: 0,
        oldest_pending_created_at_unix_ms: None,
        oldest_pending_age_ms: None,
        oldest_pending_complete: source_complete && items.len() <= MAX_DIAGNOSTIC_SAMPLES,
        lifetime_delivery_admitted: None,
        lifetime_delivery_deduplicated: None,
        recorded_renewal_attempts: None,
        lifetime_renewal_attempts: None,
    };
    let mut attempts = Some(0_u64);
    for item in items.iter().take(MAX_DIAGNOSTIC_SAMPLES) {
        let Some(value) = item.get("diagnostics") else {
            out.unavailable += 1;
            out.oldest_pending_complete = false;
            continue;
        };
        let Ok(diagnostic) = serde_json::from_value::<ProcessDiagnostics>(value.clone()) else {
            out.unavailable += 1;
            out.oldest_pending_complete = false;
            continue;
        };
        if diagnostic.version != 1 || !diagnostic.non_authoritative {
            out.unavailable += 1;
            out.oldest_pending_complete = false;
            continue;
        }
        out.sampled += 1;
        out.resource_joins_incomplete += usize::from(!diagnostic.resources_complete);
        let phase = item
            .get("wait")
            .and_then(|v| v.get("phase"))
            .and_then(|v| v.as_str());
        out.waits_pending += usize::from(phase == Some("armed"));
        out.waits_ready += usize::from(phase == Some("ready"));
        out.waits_confirmed += usize::from(phase == Some("confirmed"));
        out.delivery_unknown += usize::from(
            phase == Some("delivery_unknown")
                || diagnostic.intent_state.as_deref() == Some("unknown"),
        );
        out.delivery_admitted +=
            usize::from(diagnostic.intent_state.as_deref() == Some("admitted"));
        out.delivery_state_unavailable += usize::from(!diagnostic.intent_readable);
        let pending = matches!(phase, Some("armed" | "delivery_unknown"))
            || matches!(
                diagnostic.intent_state.as_deref(),
                Some("prepared" | "dispatching" | "admitted" | "unknown")
            )
            || !diagnostic.intent_readable;
        if phase.is_none() {
            out.oldest_pending_complete = false;
        }
        if pending {
            match item
                .get("execution")
                .and_then(|v| v.get("record"))
                .and_then(|v| v.get("created_at_unix_ms"))
                .and_then(|v| v.as_u64())
            {
                Some(created_at) if created_at <= diagnostic.observed_at_unix_ms => {
                    if out
                        .oldest_pending_created_at_unix_ms
                        .is_none_or(|old| created_at < old)
                    {
                        out.oldest_pending_created_at_unix_ms = Some(created_at);
                        out.oldest_pending_age_ms =
                            Some(diagnostic.observed_at_unix_ms - created_at);
                    }
                }
                _ => out.oldest_pending_complete = false,
            }
        }
        out.confirmed_live += usize::from(diagnostic.confirmed_live);
        out.unknown += usize::from(diagnostic.observation == ExecutionObservation::Unknown);
        out.terminal += usize::from(diagnostic.observation == ExecutionObservation::Terminal);
        out.prepared += usize::from(diagnostic.execution_state == ExecutionState::Prepared);
        out.finalization_pending += usize::from(diagnostic.finalization_pending);
        out.expired_claims += diagnostic
            .resources
            .iter()
            .filter(|r| {
                r.claim.is_some() && r.claim_live == Some(false) && r.remaining_ttl_ms == Some(0)
            })
            .count();
        if let Some(telemetry) = diagnostic.renewal.recorded {
            out.renewal_samples_with_evidence += 1;
            attempts = attempts.and_then(|n| n.checked_add(telemetry.history.attempt_count));
            out.latest_renewal_failed +=
                usize::from(telemetry.history.last_attempt.is_some_and(|a| !a.succeeded));
        }
    }
    if out.renewal_samples_with_evidence != 0 {
        out.recorded_renewal_attempts = attempts;
    }
    out.complete = source_complete
        && !out.truncated
        && out.unavailable == 0
        && out.resource_joins_incomplete == 0;
    out
}
