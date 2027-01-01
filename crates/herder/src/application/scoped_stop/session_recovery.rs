//! Crash recovery for a native session owner, using the ordinary scoped intent and stop gate.
mod autostart;
mod discovery;
mod handoff;
mod profile;
mod recover;
mod stages;
pub(super) mod observed_quota;
#[cfg(test)]
mod tests;
pub use profile::{RecoveryProfile, RecoveryRunner};
pub(super) use profile::route_id;
use autostart::{AgeGate, Autostart, quota_policy};
use handoff::{RecoveryHandoff, recovery_key};
use profile::select_route;
use super::{
    BoundedNativeHandoff, GateError, ScopedAuthority,
    automation_driver::AutomationTick,
    create_prompt::FreshSessionGrantPolicy,
    mcp_deliver::utc_now,
    recovery_handoff::{
        LegacyRecoveryHandoff, RecoveryWorkspaceProbe, automation_disarm_held, notice_attempt_held,
        private_json,
    },
    recovery_omniroute,
    task_reconcile::TaskReconciler,
    wait_automation::WaitAutomationApplication,
};
use crate::{
    application::reconcile::{DurableDispatch, ReceiptBinding},
    auth::identity::{Caller, ConnectionIdentity, Grant, PrincipalId},
    domain::{
        adapter::{Admission, DispatchPlan, RequestKey, SubmitError},
        address::{InstanceRef, SessionAddress, SessionRef},
        recovery::{
            RecoveryAncestor, RecoveryBoundary, RecoveryControl, RecoveryCredential,
            RecoveryFailure, RecoveryPermit, RecoveryQuotaProof, RecoveryRoute, SameRouteRetry,
        },
    },
};
pub use discovery::{RecoveryDiscovery, RecoveryListing, RecoveryPage};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use stages::{RecoveryAttempt, RecoveryStage};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

const RECOVERY_MESSAGE: &str = "Продолжай прерванную задачу с места остановки. Сначала проверь результаты уже выполненных действий и сохрани их.";
const MAX_AGE_MS: u64 = 48 * 60 * 60 * 1000;
const SCAN_INTERVAL: Duration = Duration::from_secs(30);
const SCAN_BUDGET: Duration = Duration::from_secs(8);
const PAGE_SIZE: u32 = 32;
const MAX_STARTS_PER_TICK: u32 = 8;
const RETAIN_UNTIL: &str = "9999-12-31T23:59:59Z";

// The driver supplies the page observation; the policy itself has no I/O.
fn scan_interval_after_page(error: Option<&GateError>) -> Duration {
    match error {
        // Contention did not inspect any session or submit any native work.
        // Retry at the next existing driver tick, without a new timer or loop.
        Some(GateError::Busy) => Duration::ZERO,
        _ => SCAN_INTERVAL,
    }
}

fn now_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

fn recent(timestamp_ms: u64) -> bool {
    now_ms()
        .and_then(|now| now.checked_sub(timestamp_ms))
        .is_some_and(|age| age <= MAX_AGE_MS)
}

#[derive(Clone)]
pub struct SessionRecovery {
    authority: Arc<ScopedAuthority>,
    control: Arc<dyn RecoveryControl>,
    policy: Arc<dyn FreshSessionGrantPolicy + Send + Sync>,
    waits: Arc<WaitAutomationApplication>,
    reconciler: Arc<dyn TaskReconciler>,
    profile: RecoveryProfile,
    discovery: RecoveryDiscovery,
    scan: Arc<Mutex<Scan>>,
    age_gate: Arc<AgeGate>,
}

#[derive(Default)]
struct Scan {
    after: String,
    native: discovery::NativePages,
    cohort_offset: usize,
    workspaces_first: bool,
    last_tick: Option<Instant>,
}

impl AutomationTick for SessionRecovery {
    fn tick<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let Caller::Principal(principal) = identity.caller() else {
                return;
            };
            let principal = principal.id.clone();
            let identity = identity.clone();
            let authority = self.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if authority
                    .profile
                    .legacy_handoff
                    .as_ref()
                    .is_some_and(|handoff| !handoff.released())
                {
                    // A legacy owner may have scanned the native session before the
                    // handoff was activated. Do not let that 30-second cooldown delay
                    // the first recovery scan after activation.
                    if let Ok(mut scan) = authority.scan.lock() {
                        scan.last_tick = None;
                    }
                    observed_quota::clear_instance(&authority.authority, &principal, authority.control.instance());
                    return;
                }
                let Ok(mut scan) = authority.scan.lock() else {
                    return;
                };
                if scan
                    .last_tick
                    .is_some_and(|last| last.elapsed() < SCAN_INTERVAL)
                {
                    return;
                }
                scan.last_tick = Some(Instant::now());
                let began = Instant::now();
                let handoff = authority.profile.legacy_handoff.as_ref();
                if let Some(ids) = handoff
                    .filter(|h| !h.scans_workspaces())
                    .and_then(LegacyRecoveryHandoff::cohort)
                {
                    authority.recover_cohort(
                        &identity,
                        &principal,
                        ids,
                        &mut scan.cohort_offset,
                        began + SCAN_BUDGET,
                        MAX_STARTS_PER_TICK,
                    );
                    return;
                }
                let instance = authority.control.instance();
                let wide = handoff.is_some_and(|h| h.instance_wide || h.scans_workspaces());
                // A settled or archived thread can disappear from listing while its
                // previous admission still needs receipt reconciliation.
                let sessions = authority.session_page(&principal, instance, &scan.after, wide);
                if scan_interval_after_page(sessions.as_ref().err()).is_zero() {
                    scan.last_tick = None;
                }
                let Ok(sessions) = sessions else {
                    observed_quota::clear_instance(&authority.authority, &principal, instance);
                    return;
                };
                let mut starts = 0;
                let registered_budget = if wide { SCAN_BUDGET / 2 } else { SCAN_BUDGET };
                for session in &sessions {
                    if began.elapsed() >= registered_budget {
                        break;
                    }
                    scan.after.clone_from(&session.0);
                    if wide {
                        if let Some(grants) = authority.grants(&principal, instance, session) {
                            let _ = authority
                                .reconcile_pending(&identity, &grants, &principal, session);
                        }
                    } else if authority
                        .recover(&identity, &principal, session)
                        .unwrap_or(false)
                    {
                        starts += 1;
                        if starts >= MAX_STARTS_PER_TICK {
                            return;
                        }
                    }
                }
                if sessions.len() < PAGE_SIZE as usize
                    && sessions.last().is_none_or(|s| scan.after == s.0)
                {
                    scan.after.clear();
                }
                if wide {
                    authority.discover_scope(&identity, &principal, &mut scan, began + SCAN_BUDGET);
                }
            })
            .await;
        })
    }
}
