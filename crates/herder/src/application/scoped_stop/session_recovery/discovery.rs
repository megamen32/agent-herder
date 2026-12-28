use super::{
    MAX_AGE_MS, MAX_STARTS_PER_TICK, PAGE_SIZE, Scan, SessionRecovery, now_ms, recent, utc_now,
};
use crate::application::scoped_stop::GateError;
use crate::application::scoped_stop::registration::{BoundedSessionProbe, RegistrationRequest};
use crate::auth::identity::{ConnectionIdentity, Grant, PrincipalId};
use crate::domain::{
    adapter::ReadError,
    address::{SessionAddress, SessionRef},
};
use rusqlite::{OptionalExtension, params};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::Arc,
    time::Instant,
};

#[path = "discovery_decide.rs"]
mod decide;
use decide::{
    RecoveryCandidateDecision, RecoveryCandidateFacts, RecoveryScanDeadline, RecoveryScanPlan,
    RecoveryScanSource, recovery_candidate_decision, recovery_scan_plan,
};

/// A page from this owner's native instance, ordered by last activity.
pub struct RecoveryPage {
    /// Native ID and Unix milliseconds of last activity.
    pub sessions: Vec<(String, u64)>,
    pub next_cursor: Option<String>,
}

impl RecoveryPage {
    fn recent_window(mut self, now: u64) -> Self {
        let oldest = now.saturating_sub(MAX_AGE_MS);
        // Both native indices order by updated time across pages. Only a
        // nonempty page wholly below the time window proves the end of it.
        if !self.sessions.is_empty() && self.sessions.iter().all(|(_, t)| *t < oldest) {
            self.next_cursor = None;
        }
        self.sessions.retain(|(_, t)| (oldest..=now).contains(t));
        self
    }
}

pub trait RecoveryListing: BoundedSessionProbe + Send + Sync {
    fn list_recent(&self, cursor: Option<&str>, limit: u32) -> Result<RecoveryPage, ReadError>;
    /// Prove the ID is missing on this instance or outside its native namespace.
    /// An unavailable reader cannot release the compatibility writer.
    fn confirms_absence(&self, native_id: &str) -> bool;
}

#[derive(Clone)]
pub struct RecoveryDiscovery {
    listing: Arc<dyn RecoveryListing>,
    grants: Vec<Grant>,
}

impl RecoveryDiscovery {
    pub fn new(listing: Arc<dyn RecoveryListing>, grants: Vec<Grant>) -> Self {
        Self { listing, grants }
    }
}

#[derive(Default)]
pub(super) struct NativePages {
    cursor: Option<String>,
    pending: VecDeque<(String, u64)>,
    cursor_failures: u8,
}

impl NativePages {
    fn in_progress(&self) -> bool {
        !self.pending.is_empty() || self.cursor.is_some()
    }

    fn tick(
        &mut self,
        mut list: impl FnMut(Option<&str>) -> Result<RecoveryPage, ReadError>,
        deadline: Instant,
        mut visit: impl FnMut(&str, u64) -> bool,
    ) {
        // Check recent activity on every tick while reserving half the time
        // for the existing sweep. The head probe never advances its cursor.
        let now = Instant::now();
        if self.in_progress()
            && Self::default().visit(
                &mut list,
                1,
                now + deadline.saturating_duration_since(now) / 2,
                &mut visit,
            )
        {
            return;
        }
        self.visit(list, 4, deadline, visit);
    }

    fn visit(
        &mut self,
        mut list: impl FnMut(Option<&str>) -> Result<RecoveryPage, ReadError>,
        page_budget: usize,
        deadline: Instant,
        mut visit: impl FnMut(&str, u64) -> bool,
    ) -> bool {
        let mut pages = 0;
        let mut inspected = 0;
        while Instant::now() < deadline && inspected < PAGE_SIZE {
            if let Some((id, updated)) = self.pending.pop_front() {
                inspected += 1;
                if visit(&id, updated) {
                    return true;
                }
                if !self.in_progress() {
                    return false;
                }
                continue;
            }
            if pages == page_budget {
                return false;
            }
            let Ok(mut page) = list(self.cursor.as_deref()) else {
                // Retry the same page after a busy reader. A repeatedly rejected
                // cursor (e.g. after a native restart) needs a fresh traversal.
                self.cursor_failures += 1;
                if self.cursor_failures >= 3 {
                    self.cursor = None;
                    self.cursor_failures = 0;
                }
                return false;
            };
            self.cursor_failures = 0;
            pages += 1;
            if page.sessions.len() > PAGE_SIZE as usize {
                self.cursor = None;
                return false;
            }
            self.cursor = page
                .next_cursor
                .filter(|v| !v.is_empty() && Some(v) != self.cursor.as_ref());
            page.sessions
                .sort_by_key(|(_, updated)| std::cmp::Reverse(*updated));
            self.pending = page.sessions.into();
            if !self.in_progress() {
                return false;
            }
        }
        false
    }
}

impl SessionRecovery {
    pub(super) fn recover_cohort(
        &self,
        identity: &ConnectionIdentity,
        principal: &PrincipalId,
        ids: &BTreeSet<String>,
        offset: &mut usize,
        deadline: Instant,
        start_limit: u32,
    ) {
        let mut starts = 0;
        for id in ids.iter().skip(*offset).take(PAGE_SIZE as usize) {
            if recovery_candidate_decision(RecoveryCandidateFacts::Budget {
                remaining: deadline.saturating_duration_since(Instant::now()),
                starts,
                start_limit,
            }) == RecoveryCandidateDecision::Stop
            {
                break;
            }
            *offset += 1;
            if self
                .recover_listed(identity, principal, id)
                .unwrap_or(false)
            {
                starts += 1;
            }
        }
        if *offset == ids.len() {
            *offset = 0;
        }
    }

    pub(super) fn discover_scope(
        &self,
        identity: &ConnectionIdentity,
        principal: &PrincipalId,
        scan: &mut Scan,
        deadline: Instant,
    ) {
        let ids = self
            .profile
            .legacy_handoff
            .as_ref()
            .and_then(|h| h.cohort());
        match recovery_scan_plan(ids.is_some(), scan.workspaces_first, MAX_STARTS_PER_TICK) {
            RecoveryScanPlan::NativeOnly { start_limit } => {
                self.discover(identity, principal, &mut scan.native, deadline, start_limit);
            }
            RecoveryScanPlan::Split {
                first,
                second,
                next_native_first,
            } => {
                // Observe the same monotonic boundary once, after reading the cohort.
                // Deadline tags retain nanosecond precision and the original end Instant.
                let now = Instant::now();
                let halfway = now + deadline.saturating_duration_since(now) / 2;
                scan.workspaces_first = next_native_first;
                let ids = ids.expect("split scan has a cohort");
                for step in [first, second] {
                    let until = match step.deadline {
                        RecoveryScanDeadline::Halfway => halfway,
                        RecoveryScanDeadline::End => deadline,
                    };
                    match step.source {
                        RecoveryScanSource::Native => self.discover(
                            identity,
                            principal,
                            &mut scan.native,
                            until,
                            step.start_limit,
                        ),
                        RecoveryScanSource::Cohort => self.recover_cohort(
                            identity,
                            principal,
                            ids,
                            &mut scan.cohort_offset,
                            until,
                            step.start_limit,
                        ),
                    }
                }
            }
        }
    }

    fn discover(
        &self,
        identity: &ConnectionIdentity,
        principal: &PrincipalId,
        scan: &mut NativePages,
        deadline: Instant,
        start_limit: u32,
    ) {
        let listing = self.discovery.listing.as_ref();
        if recovery_candidate_decision(RecoveryCandidateFacts::SourceInstance {
            matches: listing.instance() == self.control.instance(),
        }) == RecoveryCandidateDecision::Skip
            || recovery_candidate_decision(RecoveryCandidateFacts::SourceHarness {
                matches: listing.harness() == self.control.harness(),
            }) == RecoveryCandidateDecision::Skip
        {
            return;
        }
        let mut starts = 0;
        let Some(now) = now_ms() else { return };
        let exact = self
            .profile
            .legacy_handoff
            .as_ref()
            .and_then(|h| h.cohort());
        let visit = |id: &str, updated| {
            // Explicit IDs have their own cursor, including IDs absent from
            // the native recent page.
            let in_cohort = exact.is_some_and(|ids| ids.contains(id));
            if recovery_candidate_decision(RecoveryCandidateFacts::NativeMembership { in_cohort })
                == RecoveryCandidateDecision::Continue
                // Keep the clock observation after the cohort decision, as before.
                && recovery_candidate_decision(RecoveryCandidateFacts::NativeRecency {
                    is_recent: recent(updated),
                }) == RecoveryCandidateDecision::Continue
                && self
                    .recover_listed(identity, principal, id)
                    .unwrap_or(false)
            {
                starts += 1;
            }
            starts >= start_limit
        };
        scan.tick(
            |cursor| {
                listing
                    .list_recent(cursor, PAGE_SIZE)
                    .map(|p| p.recent_window(now))
            },
            deadline,
            visit,
        );
    }

    fn recover_listed(
        &self,
        identity: &ConnectionIdentity,
        principal: &PrincipalId,
        id: &str,
    ) -> Result<bool, GateError> {
        let Some(handoff) = &self.profile.legacy_handoff else {
            return Ok(false);
        };
        let probe = self.discovery.listing.as_ref();
        if recovery_candidate_decision(RecoveryCandidateFacts::SourceInstance {
            matches: probe.instance() == self.control.instance(),
        }) == RecoveryCandidateDecision::Skip
            || recovery_candidate_decision(RecoveryCandidateFacts::SourceHarness {
                matches: probe.harness() == self.control.harness(),
            }) == RecoveryCandidateDecision::Skip
        {
            return Ok(false);
        }
        let address = SessionAddress {
            instance: self.control.instance().clone(),
            native_session_id: id.into(),
        };
        let owned = handoff
            .owns_native(probe.harness(), &address)
            .map_err(|_| GateError::Unavailable)?;
        if recovery_candidate_decision(RecoveryCandidateFacts::Owner { owned })
            == RecoveryCandidateDecision::Skip
        {
            return Ok(false);
        }
        // A registered target still reconciles outstanding receipts even while
        // a stop is held. The ordinary recover path revalidates its owner grants.
        let registered = {
            let (_gate, writer) = self.authority.lock()?;
            writer.connection().query_row(
                "SELECT session_ref FROM session_bindings WHERE node_ref=?1 AND instance_id=?2 AND native_session_id=?3",
                params![address.instance.node.0, address.instance.instance_id, id], |row| row.get(0).map(SessionRef),
            ).optional().map_err(|_| GateError::Store)?
        };
        if let RecoveryCandidateDecision::Recover(session) =
            recovery_candidate_decision(RecoveryCandidateFacts::Registered(registered))
        {
            return self.recover(identity, principal, &session);
        }
        let binding = self.waits.recovery_binding(identity, &address)?;
        let session = match recovery_candidate_decision(RecoveryCandidateFacts::Binding(binding)) {
            RecoveryCandidateDecision::Recover(session) => session,
            _ => {
                let Some((_, boundary)) = self.eligible_boundary(&address)? else {
                    return Ok(false);
                };
                // The ordinary gate requires a verified binding for every native parent.
                for ancestor in &boundary.ancestors {
                    if recovery_candidate_decision(RecoveryCandidateFacts::AncestorInstance {
                        matches: ancestor.address.instance == address.instance,
                    }) == RecoveryCandidateDecision::Invalid
                    {
                        return Err(GateError::Invalid);
                    }
                    let exists = self
                        .waits
                        .recovery_binding(identity, &ancestor.address)?
                        .is_some();
                    if recovery_candidate_decision(RecoveryCandidateFacts::AncestorBinding {
                        exists,
                    }) == RecoveryCandidateDecision::Register
                    {
                        self.register_discovered(identity, &ancestor.address)?;
                    }
                }
                self.register_discovered(identity, &address)?
            }
        };
        self.recover(identity, principal, &session)
    }

    fn register_discovered(
        &self,
        identity: &ConnectionIdentity,
        address: &SessionAddress,
    ) -> Result<SessionRef, GateError> {
        let harness = self.control.harness();
        let owned = self
            .profile
            .legacy_handoff
            .as_ref()
            .is_some_and(|h| h.owns_native(harness, address).unwrap_or(false));
        if recovery_candidate_decision(RecoveryCandidateFacts::RegistrationOwner { owned })
            == RecoveryCandidateDecision::Unavailable
        {
            return Err(GateError::Unavailable);
        }
        let held = self
            .profile
            .recovery_held(harness, &address.native_session_id);
        if recovery_candidate_decision(RecoveryCandidateFacts::RegistrationHold { held })
            == RecoveryCandidateDecision::Unavailable
        {
            return Err(GateError::Unavailable);
        }
        let key = format!("{harness}-recovery-register:{}", address.native_session_id);
        let now = utc_now().map_err(|_| GateError::Unavailable)?;
        self.authority
            .register_existing(
                identity,
                &self.discovery.grants,
                self.discovery.listing.as_ref(),
                RegistrationRequest {
                    native_session_id: &address.native_session_id,
                    workspace: None,
                    request_key: &key,
                    now: &now,
                        wait: std::time::Duration::ZERO,
                    },
            )
            .map(|r| SessionRef(r.session_ref))
            .map_err(|_| GateError::Unavailable)
    }
}

#[cfg(test)]
#[path = "discovery_tests.rs"]
mod tests;
