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
    time::{Duration, Instant},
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryScanSource {
    Native,
    Cohort,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryScanDeadline {
    Halfway,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RecoveryScanStep {
    source: RecoveryScanSource,
    deadline: RecoveryScanDeadline,
    start_limit: u32,
}

#[derive(Debug, PartialEq, Eq)]
enum RecoveryScanPlan {
    NativeOnly {
        start_limit: u32,
    },
    Split {
        first: RecoveryScanStep,
        second: RecoveryScanStep,
        next_native_first: bool,
    },
}

fn recovery_scan_plan(has_cohort: bool, native_first: bool, start_limit: u32) -> RecoveryScanPlan {
    if !has_cohort {
        return RecoveryScanPlan::NativeOnly { start_limit };
    }
    let native_limit = start_limit / 2;
    let cohort_limit = start_limit - native_limit;
    let (first_source, first_limit, second_source, second_limit) = if native_first {
        (
            RecoveryScanSource::Native,
            native_limit,
            RecoveryScanSource::Cohort,
            cohort_limit,
        )
    } else {
        (
            RecoveryScanSource::Cohort,
            cohort_limit,
            RecoveryScanSource::Native,
            native_limit,
        )
    };
    RecoveryScanPlan::Split {
        first: RecoveryScanStep {
            source: first_source,
            deadline: RecoveryScanDeadline::Halfway,
            start_limit: first_limit,
        },
        second: RecoveryScanStep {
            source: second_source,
            deadline: RecoveryScanDeadline::End,
            start_limit: second_limit,
        },
        next_native_first: !native_first,
    }
}

enum RecoveryCandidateFacts {
    SourceInstance {
        matches: bool,
    },
    SourceHarness {
        matches: bool,
    },
    Owner {
        owned: bool,
    },
    Budget {
        remaining: Duration,
        starts: u32,
        start_limit: u32,
    },
    Registered(Option<SessionRef>),
    Binding(Option<SessionRef>),
    AncestorInstance {
        matches: bool,
    },
    AncestorBinding {
        exists: bool,
    },
    RegistrationOwner {
        owned: bool,
    },
    RegistrationHold {
        held: bool,
    },
    NativeMembership {
        in_cohort: bool,
    },
    NativeRecency {
        is_recent: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum RecoveryCandidateDecision {
    Continue,
    Skip,
    Stop,
    Recover(SessionRef),
    Register,
    Invalid,
    Unavailable,
}

fn recovery_candidate_decision(facts: RecoveryCandidateFacts) -> RecoveryCandidateDecision {
    use RecoveryCandidateDecision as D;
    match facts {
        RecoveryCandidateFacts::SourceInstance { matches }
        | RecoveryCandidateFacts::SourceHarness { matches }
        | RecoveryCandidateFacts::NativeRecency { is_recent: matches } => {
            if matches {
                D::Continue
            } else {
                D::Skip
            }
        }
        RecoveryCandidateFacts::Owner { owned } => {
            if owned {
                D::Continue
            } else {
                D::Skip
            }
        }
        RecoveryCandidateFacts::Budget {
            remaining,
            starts,
            start_limit,
        } => {
            if remaining.is_zero() || starts >= start_limit {
                D::Stop
            } else {
                D::Continue
            }
        }
        RecoveryCandidateFacts::Registered(session) | RecoveryCandidateFacts::Binding(session) => {
            session.map_or(D::Continue, D::Recover)
        }
        RecoveryCandidateFacts::AncestorInstance { matches } => {
            if matches {
                D::Continue
            } else {
                D::Invalid
            }
        }
        RecoveryCandidateFacts::AncestorBinding { exists } => {
            if exists {
                D::Continue
            } else {
                D::Register
            }
        }
        RecoveryCandidateFacts::RegistrationOwner { owned } => {
            if owned {
                D::Continue
            } else {
                D::Unavailable
            }
        }
        RecoveryCandidateFacts::RegistrationHold { held } => {
            if held {
                D::Unavailable
            } else {
                D::Register
            }
        }
        RecoveryCandidateFacts::NativeMembership { in_cohort } => {
            if in_cohort {
                D::Skip
            } else {
                D::Continue
            }
        }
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
                },
            )
            .map(|r| SessionRef(r.session_ref))
            .map_err(|_| GateError::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn recovery_scan_plan_preserves_source_order_deadlines_and_limits() {
        let cases = [
            (
                false,
                false,
                5,
                RecoveryScanPlan::NativeOnly { start_limit: 5 },
            ),
            (
                false,
                true,
                0,
                RecoveryScanPlan::NativeOnly { start_limit: 0 },
            ),
            (
                true,
                true,
                5,
                RecoveryScanPlan::Split {
                    first: RecoveryScanStep {
                        source: RecoveryScanSource::Native,
                        deadline: RecoveryScanDeadline::Halfway,
                        start_limit: 2,
                    },
                    second: RecoveryScanStep {
                        source: RecoveryScanSource::Cohort,
                        deadline: RecoveryScanDeadline::End,
                        start_limit: 3,
                    },
                    next_native_first: false,
                },
            ),
            (
                true,
                false,
                5,
                RecoveryScanPlan::Split {
                    first: RecoveryScanStep {
                        source: RecoveryScanSource::Cohort,
                        deadline: RecoveryScanDeadline::Halfway,
                        start_limit: 3,
                    },
                    second: RecoveryScanStep {
                        source: RecoveryScanSource::Native,
                        deadline: RecoveryScanDeadline::End,
                        start_limit: 2,
                    },
                    next_native_first: true,
                },
            ),
            (
                true,
                true,
                0,
                RecoveryScanPlan::Split {
                    first: RecoveryScanStep {
                        source: RecoveryScanSource::Native,
                        deadline: RecoveryScanDeadline::Halfway,
                        start_limit: 0,
                    },
                    second: RecoveryScanStep {
                        source: RecoveryScanSource::Cohort,
                        deadline: RecoveryScanDeadline::End,
                        start_limit: 0,
                    },
                    next_native_first: false,
                },
            ),
        ];
        for (has_cohort, native_first, limit, expected) in cases {
            assert_eq!(
                recovery_scan_plan(has_cohort, native_first, limit),
                expected
            );
        }
    }

    #[test]
    fn recovery_candidate_decision_is_data_only_and_keeps_registered_reconciliation() {
        use RecoveryCandidateDecision as D;
        use RecoveryCandidateFacts as F;
        let session = || SessionRef("session".into());
        let cases = [
            (
                "foreign instance",
                F::SourceInstance { matches: false },
                D::Skip,
            ),
            (
                "same instance",
                F::SourceInstance { matches: true },
                D::Continue,
            ),
            (
                "foreign harness",
                F::SourceHarness { matches: false },
                D::Skip,
            ),
            (
                "same harness",
                F::SourceHarness { matches: true },
                D::Continue,
            ),
            ("foreign owner", F::Owner { owned: false }, D::Skip),
            ("owned", F::Owner { owned: true }, D::Continue),
            (
                "budget available",
                F::Budget {
                    remaining: Duration::from_nanos(1),
                    starts: 1,
                    start_limit: 2,
                },
                D::Continue,
            ),
            (
                "deadline reached",
                F::Budget {
                    remaining: Duration::ZERO,
                    starts: 1,
                    start_limit: 2,
                },
                D::Stop,
            ),
            (
                "starts exhausted",
                F::Budget {
                    remaining: Duration::from_secs(1),
                    starts: 2,
                    start_limit: 2,
                },
                D::Stop,
            ),
            (
                "no starts",
                F::Budget {
                    remaining: Duration::from_secs(1),
                    starts: 0,
                    start_limit: 0,
                },
                D::Stop,
            ),
            (
                "registered, before any held check",
                F::Registered(Some(session())),
                D::Recover(session()),
            ),
            ("unregistered", F::Registered(None), D::Continue),
            (
                "existing binding",
                F::Binding(Some(session())),
                D::Recover(session()),
            ),
            ("no binding", F::Binding(None), D::Continue),
            (
                "foreign ancestor",
                F::AncestorInstance { matches: false },
                D::Invalid,
            ),
            (
                "same ancestor",
                F::AncestorInstance { matches: true },
                D::Continue,
            ),
            (
                "missing ancestor",
                F::AncestorBinding { exists: false },
                D::Register,
            ),
            (
                "bound ancestor",
                F::AncestorBinding { exists: true },
                D::Continue,
            ),
            (
                "registration foreign owner",
                F::RegistrationOwner { owned: false },
                D::Unavailable,
            ),
            (
                "registration owner accepted",
                F::RegistrationOwner { owned: true },
                D::Continue,
            ),
            (
                "held registration",
                F::RegistrationHold { held: true },
                D::Unavailable,
            ),
            (
                "unheld registration",
                F::RegistrationHold { held: false },
                D::Register,
            ),
            (
                "explicit cohort uses its own cursor",
                F::NativeMembership { in_cohort: true },
                D::Skip,
            ),
            (
                "native candidate needs recency observation",
                F::NativeMembership { in_cohort: false },
                D::Continue,
            ),
            (
                "recent native candidate",
                F::NativeRecency { is_recent: true },
                D::Continue,
            ),
            (
                "native recency refused",
                F::NativeRecency { is_recent: false },
                D::Skip,
            ),
        ];
        for (name, facts, expected) in cases {
            assert_eq!(recovery_candidate_decision(facts), expected, "{name}");
        }
    }

    #[test]
    fn only_an_entirely_old_native_page_ends_the_recent_window() {
        let now = MAX_AGE_MS + 100;
        let page = |times: &[u64]| {
            RecoveryPage {
                sessions: times.iter().map(|t| (t.to_string(), *t)).collect(),
                next_cursor: Some("next".into()),
            }
            .recent_window(now)
        };
        let mixed = page(&[now + 1, 100, 99]);
        assert_eq!(mixed.sessions, [("100".into(), 100)]);
        assert!(mixed.next_cursor.is_some());
        assert!(page(&[]).next_cursor.is_some());
        assert!(page(&[99, 98]).next_cursor.is_none());
    }

    #[test]
    fn new_failure_is_revisited_on_the_first_due_tick_during_a_sweep() {
        let mut scan = NativePages::default();
        let mut admissions = Vec::new();
        let mut tail_visits = Vec::new();
        for now_seconds in [0, 15, 45] {
            scan.tick(
                |cursor| {
                    let page = cursor.unwrap_or("0").parse::<u64>().unwrap();
                    let sessions = match (page, now_seconds) {
                        (0, 0) => vec![("before-failure".into(), 1)],
                        (0, _) => vec![("overloaded".into(), 10)],
                        _ => vec![(format!("tail-{page}"), 1)],
                    };
                    Ok(RecoveryPage {
                        sessions,
                        next_cursor: Some((page + 1).to_string()),
                    })
                },
                Instant::now() + Duration::from_secs(1),
                |id, _| {
                    if id == "overloaded" && now_seconds >= 10 + 30 {
                        admissions.push(now_seconds);
                    }
                    if id.starts_with("tail-") {
                        tail_visits.push(id.to_owned());
                    }
                    false
                },
            );
        }
        assert_eq!(admissions, [45]);
        assert!(tail_visits.iter().any(|id| id == "tail-4"));
    }

    #[test]
    fn busy_reader_and_start_limit_preserve_the_page_tail_while_new_activity_is_rechecked() {
        let mut scan = NativePages::default();
        let mut busy = true;
        let mut visited = Vec::new();
        for tick in 0..30 {
            scan.tick(
                |cursor| {
                    let first = cursor.unwrap_or("0").parse::<u64>().unwrap();
                    if first == 4 && busy {
                        busy = false;
                        return Err(ReadError("reader busy".into()));
                    }
                    // Return a page in tie-breaker order; the newer row must be tried first.
                    let newest = if first == 0 && tick > 0 {
                        "fresh".into()
                    } else {
                        first.to_string()
                    };
                    Ok(RecoveryPage {
                        sessions: vec![
                            ((first + 1).to_string(), 99 - first),
                            (newest, 100 - first),
                        ],
                        next_cursor: (first < 16).then(|| (first + 2).to_string()),
                    })
                },
                Instant::now() + Duration::from_secs(1),
                |id, _| {
                    if visited.iter().any(|seen| seen == id) {
                        return false;
                    }
                    visited.push(id.to_owned());
                    true // The tick's last available start.
                },
            );
            if visited.last().map(String::as_str) == Some("17") {
                break;
            }
        }
        let fresh = visited.iter().position(|id| id == "fresh").unwrap();
        assert!(fresh > 0 && fresh < visited.len() - 1);
        let numbered: Vec<_> = visited
            .iter()
            .filter_map(|id| id.parse::<u64>().ok())
            .collect();
        assert_eq!(numbered, (0..18).collect::<Vec<_>>());
    }

    #[test]
    fn empty_pages_yield_at_the_page_budget_and_continue_with_the_saved_cursor() {
        let mut scan = NativePages::default();
        let mut requests = Vec::new();
        let mut found = Vec::new();
        for _ in 0..3 {
            scan.tick(
                |cursor| {
                    let page = cursor.unwrap_or("0").parse::<usize>().unwrap();
                    requests.push(page);
                    Ok(RecoveryPage {
                        sessions: if page == 9 {
                            vec![("late".into(), 1)]
                        } else {
                            vec![]
                        },
                        next_cursor: (page < 9).then(|| (page + 1).to_string()),
                    })
                },
                Instant::now() + Duration::from_secs(1),
                |id, _| {
                    found.push(id.to_owned());
                    false
                },
            );
        }
        assert_eq!(requests, [0, 1, 2, 3, 0, 4, 5, 6, 7, 0, 8, 9]);
        assert_eq!(found, ["late"]);
        assert!(!scan.in_progress());
    }
}
