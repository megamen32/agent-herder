//! Turn projection of one exact registry record. The caller owns persistence,
//! admission gates and native reads. All times are epoch milliseconds.
use super::launcher_identity::{NativeIdentity, cold_failure, normalize, reboot_input};
use crate::domain::harness_caps::HarnessCaps;

#[derive(Clone, Copy)]
pub struct Snapshot<'a> {
    pub harness: &'a str,
    pub caps: &'a HarnessCaps,
    pub session: &'a str,
    pub cwd: &'a str,
    pub turn: &'a str,
    pub running: bool,
    pub permission: bool,
}

/// None for either disabled switch (including inherited launcher permission).
pub fn adopt(
    listed: Snapshot<'_>,
    fresh: Snapshot<'_>,
    session_enabled: bool,
    enabled_autopilot_cwd: Option<&str>,
) -> Option<NativeIdentity> {
    let cwd = normalize(listed.cwd);
    let turn = listed.turn.trim();
    if !session_enabled
        || normalize(enabled_autopilot_cwd?) != cwd
        || !listed.cwd.starts_with('/')
        || turn.is_empty()
        || listed.session != fresh.session
        || ![listed, fresh].iter().all(|s| {
            s.caps.adopt_running
                && s.running
                && !s.permission
                && normalize(s.cwd) == cwd
                && s.turn.trim() == turn
        })
    {
        return None;
    }
    Some(NativeIdentity {
        turn_id: Some(turn.into()),
        input_id: None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Failed,
    Disconnected,
    Stalled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Pending,
    InProgress,
    Completed,
    Failed,
    Answered,
    HumanStopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    pub at: i64,
    pub fingerprint: String,
    pub last_progress: i64,
    pub last_fingerprint: String,
    pub pending_delivery: bool,
    pub phase: Phase,
    pub terminal_at: Option<i64>,
    pub retries: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    pub turn: String,
    pub message: String,
    pub input: String,
    pub generation: String,
    pub prior_generation: String,
    pub prior: Accepted,
    pub dispatching: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exhausted {
    Archived,
    Quota(i64),
    Other,
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub generation: String,
    pub active: Option<NativeIdentity>,
    pub recovery: Option<(NativeIdentity, Failure, i64)>,
    pub accepted: Option<Accepted>,
    pub non_retryable: bool,
    pub reboot: Option<Marker>,
    pub history: Vec<Marker>,
    pub attempts: u32,
    pub exhausted: Option<Exhausted>,
}

pub enum Evidence {
    AutoPrompt,
    NonemptyAssistant(Option<i64>),
    Cancelled {
        by_user: bool,
        transport_lost: bool,
        completed: Option<i64>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Wait,
    Timeout,
    Assess,
    NeedsHuman,
    Exhausted,
    Probe,
    Recover,
}

impl Turn {
    pub fn start(&mut self, id: NativeIdentity, generation: &str, fp: &str, now: i64) {
        if id == NativeIdentity::default() || self.non_retryable {
            return;
        }
        self.active = Some(id);
        self.generation = generation.into();
        if self.exhausted.take().is_some() {
            self.attempts = 0;
        }
        if let Some(a) = &mut self.accepted {
            a.phase = Phase::InProgress;
            a.terminal_at = None;
            a.pending_delivery = false;
            a.last_progress = now;
            a.last_fingerprint = fp.into();
        }
    }

    /// True means remove the exact record, even during a reserved attempt.
    pub fn completed(&self, id: &NativeIdentity) -> bool {
        self.active
            .as_ref()
            .or_else(|| self.recovery.as_ref().map(|r| &r.0))
            .is_some_and(|active| active.matches_event(id))
    }

    pub fn fail(&mut self, id: &NativeIdentity, cause: Failure, current: bool, now: i64) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        if !current
            || self.non_retryable
            || (cause != Failure::Disconnected && !active.matches_event(id))
        {
            return false;
        }
        self.recovery = Some((active.clone(), cause, now));
        self.active = None;
        self.attempts = 0;
        self.exhausted = None;
        true
    }

    pub fn cold(&mut self, id: NativeIdentity, now: i64) {
        if let Some(id) = cold_failure(
            self.active.as_ref(),
            self.accepted.is_some() || self.non_retryable,
            id,
        ) {
            self.recovery = Some((id, Failure::Failed, now));
            self.active = None;
        }
    }

    pub fn accept(&mut self, generation: &str, fp: &str, pending: bool, now: i64) {
        let retries = match &self.accepted {
            Some(a) if matches!(a.phase, Phase::Completed | Phase::Failed) => {
                a.retries.saturating_add(1)
            }
            Some(a) if a.phase != Phase::Answered => a.retries,
            _ => 0,
        };
        self.generation = generation.into();
        self.attempts = 0;
        self.exhausted = None;
        self.accepted = Some(Accepted {
            at: now,
            fingerprint: fp.into(),
            last_progress: now,
            last_fingerprint: fp.into(),
            pending_delivery: pending,
            phase: Phase::Pending,
            terminal_at: None,
            retries,
        });
    }

    pub fn progress(&mut self, accepted_at: i64, fp: &str, now: i64) {
        let Some(a) = &mut self.accepted else {
            return;
        };
        if a.at != accepted_at || a.fingerprint == fp || a.terminal_at.is_some() {
            return;
        }
        a.phase = Phase::InProgress;
        a.pending_delivery = false;
        if a.last_fingerprint != fp {
            a.last_fingerprint = fp.into();
            a.last_progress = now;
        }
    }

    pub fn terminal(&mut self, accepted_at: i64, failed: bool, now: i64) {
        if let Some(a) = &mut self.accepted
            && a.at == accepted_at
            && a.terminal_at.is_none()
        {
            a.phase = if failed {
                Phase::Failed
            } else {
                Phase::Completed
            };
            a.terminal_at = Some(now);
            a.pending_delivery = false;
        }
    }

    pub fn reconcile(
        &mut self,
        events: &[Evidence],
        working: bool,
        timeout: i64,
        now: i64,
    ) -> Decision {
        if self.non_retryable {
            return Decision::NeedsHuman;
        }
        let Some(a) = &mut self.accepted else {
            return Decision::Assess;
        };
        let mut prompt = false;
        let mut answered = false;
        let mut stopped = false;
        for event in events {
            match event {
                Evidence::AutoPrompt => {
                    prompt = true;
                    answered = false;
                }
                Evidence::NonemptyAssistant(at) => {
                    answered |= at.map_or(prompt, |t| t > a.at || (prompt && t == a.at))
                }
                Evidence::Cancelled {
                    by_user: true,
                    transport_lost: false,
                    completed: Some(t),
                } => stopped |= (a.at..=now).contains(t),
                _ => (),
            }
        }
        if answered || stopped {
            a.pending_delivery = false;
            a.terminal_at = Some(now);
            if answered {
                a.phase = Phase::Answered;
                a.retries = 0;
            } else {
                a.phase = Phase::HumanStopped;
                self.non_retryable = true;
                return Decision::NeedsHuman;
            }
        }
        match a.phase {
            Phase::Pending | Phase::InProgress
                if !working && now.saturating_sub(a.last_progress) >= timeout =>
            {
                Decision::Timeout
            }
            Phase::Pending | Phase::InProgress => Decision::Wait,
            _ if a.retries >= 1 => Decision::Exhausted,
            _ => Decision::Assess,
        }
    }

    /// Only for a verified interrupted, top-level Codex turn.
    pub fn interrupted(
        &mut self,
        session: &str,
        turn: &str,
        message: &str,
        started: i64,
        generation: &str,
        now: i64,
    ) {
        let exact = Some(turn);
        let active = self.active.as_ref().and_then(|i| i.turn_id.as_deref()) == exact;
        if turn.trim().is_empty()
            || message.trim().is_empty()
            || self.non_retryable
            || !active && self.recovery.as_ref().and_then(|r| r.0.turn_id.as_deref()) != exact
        {
            return;
        }
        let Some(a) = &self.accepted else {
            return;
        };
        let input = reboot_input(session, turn, message);
        if let Some(m) = &mut self.reboot {
            if m.turn == turn && m.message == message {
                if !m.dispatching && m.generation != generation {
                    m.generation = generation.into();
                    if let Some(r) = &mut self.recovery {
                        r.2 = now;
                    }
                }
                return;
            }
            if !m.dispatching || m.prior.at == a.at || m.input == input {
                return;
            }
        }
        if a.phase != Phase::InProgress
            || a.pending_delivery
            || started.abs_diff(a.at) > 10_000
            || self.generation == generation
            || self
                .recovery
                .as_ref()
                .is_some_and(|r| r.0.input_id.as_ref() == Some(&input))
        {
            return;
        }
        let marker = Marker {
            turn: turn.into(),
            message: message.into(),
            input,
            generation: generation.into(),
            prior_generation: self.generation.clone(),
            prior: a.clone(),
            dispatching: false,
        };
        if let Some(old) = self.reboot.replace(marker) {
            self.history.push(old);
            self.history.drain(..self.history.len().saturating_sub(8));
        }
        if active {
            self.fail(&NativeIdentity::default(), Failure::Disconnected, true, now);
        } else if let Some(r) = &mut self.recovery {
            r.2 = now;
        }
        self.attempts = 0;
        self.exhausted = None;
    }

    /// Claim a ready marker or release a dispatch only on definite non-submission.
    pub fn dispatch(&mut self, expected: &Marker, generation: &str, not_submitted: bool) -> bool {
        if !not_submitted && self.accepted.as_ref() != Some(&expected.prior) {
            return false;
        }
        let Some(m) = &mut self.reboot else {
            return false;
        };
        if m != expected
            || m.generation != generation
            || m.dispatching != not_submitted
            || self.non_retryable
        {
            return false;
        }
        m.dispatching = !not_submitted;
        true
    }

    pub fn next(&self, generation: &str, now: i64) -> Decision {
        if self.non_retryable {
            return Decision::NeedsHuman;
        }
        match self.exhausted {
            Some(Exhausted::Archived) => return Decision::Probe,
            Some(Exhausted::Quota(at)) if at <= now => return Decision::Probe,
            Some(Exhausted::Quota(_)) => return Decision::Wait,
            Some(Exhausted::Other) => return Decision::Exhausted,
            None => (),
        }
        let Some((id, ..)) = &self.recovery else {
            return Decision::Wait;
        };
        if let Some(a) = &self.accepted {
            if a.phase == Phase::Answered {
                return Decision::Assess;
            }
            if a.terminal_at.is_none() {
                if !self.reboot.as_ref().is_some_and(|m| {
                    !m.dispatching
                        && m.prior == *a
                        && m.generation == generation
                        && id.turn_id.as_ref() == Some(&m.turn)
                }) {
                    return Decision::Wait;
                }
            } else if a.retries >= 1 {
                return Decision::Exhausted;
            }
        }
        Decision::Recover
    }

    pub fn restored(&mut self, generation: &str, now: i64) {
        if self.next(generation, now) == Decision::Probe {
            self.generation = generation.into();
            self.exhausted = None;
            self.attempts = 0;
        }
    }
}

#[cfg(test)]
mod tests;
