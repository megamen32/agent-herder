//! Pure decisions for canonical one-shot waits. No clock or storage access.
use super::{Result, WaitRule, WaitState, utc_millis};
use crate::mcp::catalog::{AutomationRule, TimerTrigger};
use chrono::DateTime;
use std::collections::{HashMap, HashSet};

fn binding(rule: &AutomationRule) -> Option<&crate::mcp::catalog::WaitBinding> {
    match rule {
        AutomationRule::Timer { binding, .. }
        | AutomationRule::SessionCompletion { binding, .. } => binding.as_ref(),
        _ => None,
    }
}

pub(super) fn expired(rule: &AutomationRule, now: u64) -> Result<bool> {
    let Some(at) = binding(rule).and_then(|b| b.expires_at.as_ref()) else {
        return Ok(false);
    };
    Ok(now >= deadline(0, &TimerTrigger::At { at: at.clone() })?)
}

pub(super) fn validate_binding(rule: &AutomationRule) -> Result<()> {
    let Some(b) = binding(rule) else {
        return Ok(());
    };
    let expiry = b
        .expires_at
        .as_ref()
        .map(|at| deadline(0, &TimerTrigger::At { at: at.clone() }))
        .transpose()?;
    if let Some(id) = &b.human_request_id {
        let AutomationRule::Timer {
            trigger: trigger @ TimerTrigger::At { .. },
            ..
        } = rule
        else {
            return Err("invalid_question_deadline");
        };
        if id.trim().is_empty() || id.len() > 128 || Some(deadline(0, trigger)?) != expiry {
            return Err("invalid_question_deadline");
        }
    }
    for (session, turn) in &b.turns {
        if turn.trim().is_empty()
            || !matches!(rule, AutomationRule::SessionCompletion { dependencies, .. } if dependencies.contains(session))
        {
            return Err("invalid_dependency_turn");
        }
    }
    Ok(())
}

pub(super) fn wait_for_next(rule: &AutomationRule, proof: &super::SessionProof) -> bool {
    binding(rule).and_then(|b| b.turns.get(&proof.session_ref)).is_none()
        && proof.native_turn.as_ref().is_some_and(|t| t.status.terminal())
}

pub(super) fn matches_dependency(captured: Option<&str>, next: bool, observed: &str) -> bool {
    captured.is_some_and(|id| if next { id != observed } else { id == observed })
}

pub(super) fn check_turn(rule: &AutomationRule, proof: &super::SessionProof) -> Result<()> {
    if let Some(expected) = binding(rule).and_then(|b| b.turns.get(&proof.session_ref))
        && proof.native_turn.as_ref().map(|t| &t.turn_id) != Some(expected)
    {
        return Err("dependency_turn_changed");
    }
    Ok(())
}

/// Admission uses the scoped canonical rule reference, not a raw client key.
/// Compare before resolving relative time or recapturing a dependency turn.
pub(super) fn check_retry(
    saved: (&str, &str, &AutomationRule),
    requested: (&str, &str, &AutomationRule),
) -> Result<()> {
    if saved == requested {
        Ok(())
    } else {
        Err("idempotency_conflict")
    }
}

/// Absolute canonical timers can already be due (including on first admission).
pub(super) fn deadline(now: u64, trigger: &TimerTrigger) -> Result<u64> {
    let ms = match trigger {
        TimerTrigger::Delay { delay_ms } if *delay_ms > 0 => {
            now.checked_add(*delay_ms).ok_or("invalid_timer")?
        }
        TimerTrigger::Delay { .. } => return Err("invalid_timer"),
        TimerTrigger::Slot { at_ms, .. } => *at_ms,
        TimerTrigger::At { at } => {
            // Chrono also accepts a space, lowercase separators and leap seconds.
            let bytes = at.as_bytes();
            if at.len() > 128
                || bytes.get(10) != Some(&b'T')
                || bytes.get(17..19) == Some(b"60")
                || at.ends_with('z')
                || at.ends_with("-00:00")
                || !at.is_ascii()
            {
                return Err("invalid_timer");
            }
            DateTime::parse_from_rfc3339(at)
                .map_err(|_| "invalid_timer")?
                .timestamp_millis()
                .try_into()
                .map_err(|_| "invalid_timer")?
        }
    };
    utc_millis(ms)?;
    Ok(ms)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    At(u64),
    /// Counts come from the validated, unique session + native turn proofs.
    Dependencies {
        completed: usize,
        total: usize,
    },
}

/// Borrow the persisted identity and state. No second serialized wait format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wait<'a> {
    pub rule_ref: &'a str,
    pub phase: &'a str,
    pub cancelled: bool,
    pub trigger: Trigger,
}

impl<'a> Wait<'a> {
    pub(super) fn snapshot(rule: &'a WaitRule, state: &'a WaitState) -> Self {
        Self {
            rule_ref: &rule.rule_ref,
            phase: &state.phase,
            cancelled: state.wake_cancelled,
            trigger: match rule.due_unix_ms {
                Some(ms) => Trigger::At(ms),
                None => Trigger::Dependencies {
                    completed: state.completed_dependencies.len(),
                    total: rule.dependencies.len(),
                },
            },
        }
    }

    pub(super) fn ready(self, now: u64) -> bool {
        !self.cancelled
            && self.phase == "armed"
            && match self.trigger {
                Trigger::At(ms) => now >= ms,
                Trigger::Dependencies { completed, total } => {
                    (1..=32).contains(&total) && completed == total
                }
            }
    }
}

#[derive(Debug, PartialEq)]
enum Slot {
    Send,
    Defer,
    Skip,
}

fn slot(now: u64, due: u64, grace: Option<u64>, busy: bool) -> Slot {
    match grace {
        Some(ms) if busy || now.saturating_sub(due) >= ms => Slot::Skip,
        _ if busy => Slot::Defer,
        _ => Slot::Send,
    }
}

impl super::WaitAutomationApplication {
    pub(super) async fn timer_ready(
        &self,
        rule: &WaitRule,
        revision: u64,
        state: &mut WaitState,
    ) -> Result<bool> {
        if !Wait::snapshot(rule, state).ready(super::now_ms()?) {
            return Ok(false);
        }
        let AutomationRule::Timer {
            trigger: TimerTrigger::Slot { at_ms, grace_ms },
            ..
        } = &rule.rule
        else {
            return Ok(true);
        };
        let turn = self.source.turn(&rule.target).await?;
        match slot(
            super::now_ms()?,
            *at_ms,
            *grace_ms,
            turn.is_some_and(|t| !t.status.terminal()),
        ) {
            Slot::Send => Ok(true),
            Slot::Defer => Ok(false),
            Slot::Skip => {
                state.cancel("slot_skipped");
                self.state_cas(rule, revision, state)?;
                Ok(false)
            }
        }
    }
}

#[test]
fn cadence_slot_policy() {
    assert_eq!(
        deadline(
            1,
            &TimerTrigger::Slot {
                at_ms: 10,
                grace_ms: None
            }
        ),
        Ok(10)
    );
    assert_eq!(slot(10, 10, None, true), Slot::Defer);
    assert_eq!(slot(10, 10, Some(60_000), true), Slot::Skip);
    assert_eq!(slot(60_009, 10, Some(60_000), false), Slot::Send);
    assert_eq!(slot(60_010, 10, Some(60_000), false), Slot::Skip);
}

impl WaitState {
    pub(super) fn begin_dispatch(&mut self) -> Result<()> {
        if self.wake_cancelled || self.phase != "armed" {
            return Err("invalid_wait_state");
        }
        self.phase = "dispatching".into();
        self.detail = None;
        Ok(())
    }

    pub(super) fn apply_intent(&mut self, rule: &WaitRule, intent: &str) -> Result<()> {
        if !self.wake_cancelled {
            self.phase = recover(Wait::snapshot(rule, self), Some(intent.try_into()?))?.into();
        }
        Ok(())
    }

    /// Only the immediate dispatch response can prove no effect. A missing
    /// receipt after a restart is never sufficient evidence for a retry.
    pub(super) fn missing_intent(&mut self, no_effect: bool) {
        if self.wake_cancelled || self.phase != "dispatching" {
            return;
        }
        let (phase, detail) = if no_effect {
            ("armed", "wake deferred; no canonical admission")
        } else {
            (
                "delivery_unknown",
                "wake outcome unknown; automatic resend is forbidden",
            )
        };
        self.phase = phase.into();
        self.detail = Some(detail.into());
    }

    pub(super) fn cancel(&mut self, detail: &str) {
        if self.phase != "cancelled" {
            self.stop_wake("cancelled");
            self.detail = Some(detail.into());
        }
    }

    fn stop_wake(&mut self, phase: &str) {
        self.phase = phase.into();
        self.wake_cancelled = true;
        self.cancel_generation = self.cancel_generation.saturating_add(1);
    }

    pub(super) fn change_phase(&mut self, actual: u64, expected: u64, phase: &str) -> Result<bool> {
        if self.phase == phase {
            return Ok(false);
        }
        if actual != expected {
            return Err("revision_conflict");
        }
        match phase {
            "cancelled" => self.stop_wake(phase),
            "paused" if !self.settled() => self.stop_wake(phase),
            _ => return Err("wait_already_resolved"),
        }
        Ok(true)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action<'a> {
    /// Candidate only. The adapter must revalidate proofs and CAS before sending.
    Dispatch(&'a str),
}

/// Preserve input order; contradictory copies of a rule require a fresh read.
pub fn due<'a>(now: u64, waits: &[Wait<'a>]) -> Vec<Action<'a>> {
    let mut seen = HashMap::new();
    let mut conflicts = HashSet::new();
    let mut actions = Vec::new();
    for &wait in waits {
        if let Some(previous) = seen.insert(wait.rule_ref, wait) {
            if previous != wait {
                conflicts.insert(wait.rule_ref);
            }
        } else if wait.ready(now) {
            actions.push(Action::Dispatch(wait.rule_ref));
        }
    }
    actions.retain(|Action::Dispatch(id)| !conflicts.contains(id));
    actions
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receipt {
    Confirmed,
    Rejected,
    Admitted,
    Unknown,
}

impl TryFrom<&str> for Receipt {
    type Error = &'static str;
    fn try_from(intent: &str) -> Result<Self> {
        match intent {
            "confirmed" => Ok(Self::Confirmed),
            "rejected" => Ok(Self::Rejected),
            "admitted" => Ok(Self::Admitted),
            "unknown" | "prepared" | "dispatching" => Ok(Self::Unknown),
            _ => Err("delivery_state_invalid"),
        }
    }
}

/// The receipt must belong to the persisted delivery task. Missing evidence
/// after the dispatch CAS never authorizes another send.
pub fn recover(wait: Wait<'_>, receipt: Option<Receipt>) -> Result<&str> {
    if wait.cancelled
        || matches!(
            wait.phase,
            "cancelled" | "paused" | "confirmed" | "rejected" | "failed"
        )
    {
        return Ok(wait.phase);
    }
    match receipt {
        Some(Receipt::Confirmed) => Ok("confirmed"),
        Some(Receipt::Rejected) => Ok("rejected"),
        Some(Receipt::Admitted) => Ok("waiting_receipt"),
        Some(Receipt::Unknown) => Ok("delivery_unknown"),
        None => match wait.phase {
            "armed" => Ok("armed"),
            "dispatching" | "waiting_receipt" | "delivery_unknown" => Ok("delivery_unknown"),
            _ => Err("invalid_wait_state"),
        },
    }
}

/// Adapters own the durable payload, revision and scoped authorization.
pub trait WaitStore {
    type Error;
    type Snapshot;
    fn load(&self, rule_ref: &str) -> std::result::Result<Self::Snapshot, Self::Error>;
    fn compare_and_swap(
        &self,
        rule_ref: &str,
        revision: u64,
        next: &Self::Snapshot,
    ) -> std::result::Result<bool, Self::Error>;
}

pub trait Delivery {
    type Error;
    fn dispatch(&self, action: Action<'_>) -> std::result::Result<Receipt, Self::Error>;
    fn receipt(&self, rule_ref: &str) -> std::result::Result<Option<Receipt>, Self::Error>;
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::{NativeOwner, SessionProof};
    use super::*;

    pub(in super::super) fn timer() -> WaitRule {
        WaitRule {
            version: 1,
            rule_ref: "timer".into(),
            principal: "p".into(),
            session_ref: "s".into(),
            request_key: "k".into(),
            rule: AutomationRule::Timer {
                binding: None,
                trigger: TimerTrigger::Delay { delay_ms: 1 },
                wake_message: "wake".into(),
            },
            created_at: "1970-01-01T00:00:00Z".into(),
            due_unix_ms: Some(1),
            baseline: None,
            target: SessionProof {
                session_ref: "s".into(),
                owner: NativeOwner {
                    harness: "codex".into(),
                    native_session_id: "n".into(),
                    node_ref: "node".into(),
                    instance_ref: "instance".into(),
                },
                authority_ref: "authority".into(),
                authority_generation: "1".into(),
                scope_generation: "1".into(),
                stop_epochs: Default::default(),
                native_turn: None,
            },
            dependencies: vec![],
            next_dependencies: Default::default(),
        }
    }

    #[test]
    fn canonical_snapshot_preserves_cas_and_stop_generation() {
        let rule = timer();
        let mut state = WaitState::new(&rule);
        assert!(Wait::snapshot(&rule, &state).ready(1));
        let mut attempt = state.clone();
        attempt.begin_dispatch().unwrap();
        assert!(attempt.begin_dispatch().is_err());
        attempt.missing_intent(true);
        assert!(Wait::snapshot(&rule, &attempt).ready(2));
        attempt.begin_dispatch().unwrap();
        attempt.missing_intent(false);
        attempt.missing_intent(true);
        assert_eq!(attempt.phase, "delivery_unknown");
        attempt.apply_intent(&rule, "confirmed").unwrap();
        assert_eq!(attempt.phase, "confirmed");
        assert!(attempt.begin_dispatch().is_err());
        assert_eq!(
            state.change_phase(2, 1, "cancelled"),
            Err("revision_conflict")
        );
        assert_eq!(state, WaitState::new(&rule));
        assert_eq!(state.change_phase(2, 2, "paused"), Ok(true));
        assert!(!Wait::snapshot(&rule, &state).ready(1));
        assert_eq!(state.change_phase(3, 3, "cancelled"), Ok(true));
        assert_eq!(state.change_phase(4, 3, "cancelled"), Ok(false));
        assert_eq!(state.cancel_generation, 2);
        assert!(state.change_phase(4, 4, "paused").is_err());
        let mut stopped = WaitState::new(&rule);
        stopped.cancel("human stop");
        stopped.cancel("duplicate");
        assert_eq!(stopped.detail.as_deref(), Some("human stop"));
        assert_eq!(stopped.cancel_generation, 1);
        assert!(stopped.wake_cancelled);
    }

    #[test]
    fn retry_compares_original_payload_not_recomputed_time() {
        let rule = AutomationRule::Timer {
            binding: None,
            trigger: TimerTrigger::Delay { delay_ms: 10 },
            wake_message: "wake".into(),
        };
        let other = AutomationRule::Timer {
            binding: None,
            trigger: TimerTrigger::Delay { delay_ms: 11 },
            wake_message: "wake".into(),
        };
        let saved = ("owner", "key", &rule);
        assert_eq!(check_retry(saved, saved), Ok(()));
        for changed in [
            ("other", "key", &rule),
            ("owner", "k", &rule),
            ("owner", "key", &other),
        ] {
            assert_eq!(check_retry(saved, changed), Err("idempotency_conflict"));
        }
    }

    #[test]
    fn restart_never_replays_an_uncertain_send() {
        for phase in ["dispatching", "waiting_receipt", "delivery_unknown"] {
            let wait = Wait {
                rule_ref: "id",
                phase,
                cancelled: false,
                trigger: Trigger::At(1),
            };
            assert_eq!(recover(wait, None), Ok("delivery_unknown"));
            assert!(due(2, &[wait]).is_empty());
            for (intent, expected) in [
                ("confirmed", "confirmed"),
                ("rejected", "rejected"),
                ("admitted", "waiting_receipt"),
                ("prepared", "delivery_unknown"),
                ("unknown", "delivery_unknown"),
                ("dispatching", "delivery_unknown"),
            ] {
                let receipt = Receipt::try_from(intent).unwrap();
                assert_eq!(recover(wait, Some(receipt)), Ok(expected));
                assert_eq!(
                    recover(
                        Wait {
                            cancelled: true,
                            phase: "cancelled",
                            ..wait
                        },
                        Some(receipt)
                    ),
                    Ok("cancelled")
                );
            }
        }
        assert!(Receipt::try_from("missing").is_err());
    }

    #[test]
    fn join_and_cancellation_survive_restart() {
        let wait = Wait {
            rule_ref: "join",
            phase: "armed",
            cancelled: false,
            trigger: Trigger::Dependencies {
                completed: 2,
                total: 2,
            },
        };
        assert_eq!(recover(wait, None), Ok("armed"));
        assert_eq!(due(0, &[wait]), vec![Action::Dispatch("join")]);
        for (completed, total) in [(0, 0), (1, 2), (3, 2), (33, 33)] {
            assert!(
                due(
                    0,
                    &[Wait {
                        trigger: Trigger::Dependencies { completed, total },
                        ..wait
                    }]
                )
                .is_empty()
            );
        }
        for phase in ["cancelled", "paused", "failed", "confirmed", "rejected"] {
            let stopped = Wait { phase, ..wait };
            assert!(due(0, &[stopped]).is_empty());
            assert!(due(0, &[wait, stopped]).is_empty());
            assert_eq!(recover(stopped, None), Ok(phase));
        }
        assert!(
            due(
                0,
                &[Wait {
                    cancelled: true,
                    ..wait
                }]
            )
            .is_empty()
        );
    }

    #[test]
    fn exact_deadline_and_duplicate_snapshot() {
        let wait = Wait {
            rule_ref: "a",
            phase: "armed",
            cancelled: false,
            trigger: Trigger::At(42),
        };
        assert!(due(41, &[wait]).is_empty());
        assert_eq!(due(42, &[wait, wait]), vec![Action::Dispatch("a")]);
        assert_eq!(due(43, &[wait]), vec![Action::Dispatch("a")]);
    }

    #[test]
    fn strict_dates_and_delay_bounds() {
        for invalid in [
            "2026-02-29T00:00:00Z",
            "2026-01-01T00:00:00-00:00",
            "2026-01-01 00:00:00Z",
            "2026-01-01T00:00:60Z",
            "2026-01-01T00:00:00",
            "2026-01-01T00:00:00+24:00",
        ] {
            assert_eq!(
                deadline(0, &TimerTrigger::At { at: invalid.into() }),
                Err("invalid_timer"),
                "{invalid}"
            );
        }
        assert_eq!(
            deadline(
                999,
                &TimerTrigger::At {
                    at: "1970-01-01T01:00:00.1234+01:00".into()
                }
            ),
            Ok(123)
        );
        for (now, delay_ms) in [(0, 0), (u64::MAX, 1), (0, 253402300800000)] {
            assert!(deadline(now, &TimerTrigger::Delay { delay_ms }).is_err());
        }
        assert_eq!(deadline(1, &TimerTrigger::Delay { delay_ms: 1 }), Ok(2));
    }
}

#[cfg(test)]
#[path = "wait_binding_tests.rs"]
mod wait_binding_tests;

#[cfg(test)]
mod dependency_selection_tests {
    use super::*;
    #[test]
    fn matching_turn_identity() {
        for (captured, next, observed, expected) in [
            (Some("old"), true, "old", false),
            (Some("old"), true, "next", true),
            (Some("old"), false, "old", true),
            (Some("old"), false, "next", false),
            (None, true, "next", false),
        ] {
            assert_eq!(matches_dependency(captured, next, observed), expected);
        }
    }
}
