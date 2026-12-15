//! Shadow decisions only. The caller supplies canonical workspace keys, native
//! evidence and the latest locked receipt for this exact input after each await.
use super::launcher_identity::{Admission, continuation_input, reboot_input};
use super::launcher_turn::Marker;
use crate::domain::harness_caps::HarnessCaps;

#[cfg(test)]
mod tests;

const DAY: i64 = 86_400_000;
const FRESH: i64 = 300_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scan {
    Zcode,
    OpenCode,
    Capacity,
    Interrupted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source<'a> {
    pub provider: &'a str,
    pub session: &'a str,
    pub workspace: &'a str,
}

#[derive(Clone, Copy)]
pub struct Listing<'a> {
    pub source: Source<'a>,
    pub activity: i64,
    pub status: &'a str,
    /// Enabled root session, live epoch, no permission or human stop.
    pub allowed: bool,
    pub unchanged_since: Option<i64>,
}

/// Apply in descending activity order. Count even failed native reads.
pub fn candidate(caps: &HarnessCaps, scan: Scan, row: Listing<'_>, reads: usize, now: i64) -> bool {
    let s = row.source;
    if !row.allowed
        || s.session.trim().is_empty()
        || s.workspace.trim().is_empty()
        || row.status == "needs_input"
    {
        return false;
    }
    let cached = row
        .unchanged_since
        .is_some_and(|t| now.saturating_sub(t) < FRESH);
    match scan {
        Scan::Zcode => caps.cold_transport_recovery && row.status != "running",
        Scan::OpenCode => {
            caps.cold_error_recovery
                && row.status == "error"
                && reads < 16
                && !cached
                && (now.saturating_sub(DAY)..=now).contains(&row.activity)
        }
        Scan::Interrupted | Scan::Capacity => {
            (if scan == Scan::Interrupted {
                caps.cold_interrupted_recovery
            } else {
                caps.cold_capacity_recovery
            }) && reads < 32
                && (now.saturating_sub(2 * DAY)..=now).contains(&row.activity)
                && if scan == Scan::Interrupted {
                    row.status != "running"
                } else {
                    !cached
                }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input<'a> {
    Message(&'a str),
    Continuation { root: &'a str, activity: &'a str },
    TurnOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Boundary<'a> {
    pub source: Source<'a>,
    pub turn: &'a str,
    pub input: Input<'a>,
}

#[derive(Clone, Copy)]
pub enum Proof<'a> {
    Zcode {
        root: bool,
        started: i64,
        transport_lost: bool,
    },
    OpenCode {
        retryable: bool,
        quota: bool,
    },
    Capacity {
        provider: &'a str,
        classification: &'a str,
        code: &'a str,
        model: &'a str,
        turn: &'a str,
        completed: i64,
    },
    Interrupted {
        observed: i64,
        messages: usize,
        has_user_input: bool,
        reboot_owned: bool,
    },
}

#[derive(Clone, Copy)]
pub struct Native<'a> {
    pub boundary: Boundary<'a>,
    pub model: &'a str,
    pub status: &'a str,
    /// Completion, or start (falling back to last activity) for interruption.
    pub at: i64,
    pub proof: Proof<'a>,
    /// Fresh idle root, no STOP, permission, question, queued input, newer
    /// work or final answer. Unknown eligibility must be passed as false.
    pub eligible: bool,
    /// Explicit latest user match and negative cancellation/success/progress.
    pub exact_failure: bool,
}

/// `now` is sampled *after* reading the latest turn, including slow reads.
pub fn discover<'a>(
    caps: &HarnessCaps,
    scan: Scan,
    listed: Listing<'a>,
    n: Native<'a>,
    now: i64,
) -> Option<Boundary<'a>> {
    let b = n.boundary;
    if !candidate(caps, scan, listed, 0, now)
        || !n.eligible
        || listed.source != b.source
        || b.turn.trim().is_empty()
        || !(now.saturating_sub(2 * DAY)..=now).contains(&n.at)
    {
        return None;
    }
    let message = matches!(b.input, Input::Message(id) if !id.trim().is_empty());
    let failed = matches!(n.status, "failed" | "error");
    let valid = match (scan, n.proof) {
        (
            Scan::Zcode,
            Proof::Zcode {
                root,
                started,
                transport_lost,
            },
        ) => {
            root && message
                && started <= n.at
                && ((n.status == "error" && n.exact_failure)
                    || (n.status == "cancelled" && transport_lost))
        }
        (Scan::OpenCode, Proof::OpenCode { retryable, quota }) => {
            failed
                && message
                && n.exact_failure
                && retryable
                && !quota
                && !n.model.trim().is_empty()
                && n.at >= now.saturating_sub(DAY)
        }
        (
            Scan::Capacity,
            Proof::Capacity {
                provider,
                classification,
                code,
                model,
                turn,
                completed,
            },
        ) => {
            failed
                && (message || b.input == Input::TurnOnly)
                && provider == b.source.provider
                && classification == "model_capacity"
                && code == "serverOverloaded"
                && !model.trim().is_empty()
                && model == n.model
                && turn == b.turn
                && completed == n.at
        }
        (
            Scan::Interrupted,
            Proof::Interrupted {
                observed,
                messages,
                has_user_input,
                reboot_owned,
            },
        ) => {
            let continuation = matches!(b.input, Input::Continuation {root,activity}
                if !root.trim().is_empty() && root != b.turn && !activity.trim().is_empty());
            !reboot_owned
                && n.status == "interrupted"
                && (now.saturating_sub(FRESH)..=now).contains(&observed)
                && ((messages == 1 && message)
                    || (messages == 0 && !has_user_input && continuation))
        }
        _ => false,
    };
    valid.then_some(b)
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handoff<'a> {
    #[default]
    Skip,
    Check,
    Held,
    Unknown,
    Admitted {
        replacement: &'a str,
        pending: bool,
        failed: bool,
    },
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    #[default]
    Needed,
    Archived,
    Restored,
    Ready,
    Refused,
    Unknown,
}

#[derive(Default)]
pub struct Attempt<'a> {
    pub claimed: Option<Boundary<'a>>,
    pub fresh: Option<Boundary<'a>>,
    /// Current claim, generation, process wait and admission gates rechecked.
    pub admitted: bool,
    pub recovery: bool,
    /// Locked marker and current generation. Commit Turn::dispatch before send.
    pub reboot: Option<(&'a Marker, &'a str)>,
    pub receipt: Option<Admission>,
    pub handoff: Handoff<'a>,
    pub resume: Resume,
    pub can_restore: bool,
    pub busy_writer: bool,
    /// None means the inbox has not yet been read.
    pub queued_continuation: Option<bool>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step<'a> {
    Hold,
    Reconcile,
    Settle(Admission),
    SettleReplacement {
        replacement: &'a str,
        pending: bool,
        failed: bool,
    },
    Rollover,
    Resume,
    Unarchive,
    ResumeRestored,
    Send {
        input_id: Option<String>,
    },
    ReadInbox,
    Enqueue,
}

/// Return one operation. Persist UNKNOWN before dispatch; only a proven
/// non-submission permits the busy-writer fallback. Never retry a lost reply.
pub fn next<'a>(caps: &HarnessCaps, a: &Attempt<'a>) -> Step<'a> {
    if let Some(receipt) = a.receipt {
        match receipt {
            Admission::Unknown => return Step::Reconcile,
            Admission::Accepted | Admission::Pending => return Step::Settle(receipt),
            Admission::NotSubmitted => (),
        }
    }
    match a.handoff {
        Handoff::Admitted {
            replacement,
            pending,
            failed,
        } if !replacement.trim().is_empty() => {
            return Step::SettleReplacement {
                replacement,
                pending,
                failed,
            };
        }
        Handoff::Admitted { .. } | Handoff::Unknown => return Step::Reconcile,
        Handoff::Held => return Step::Hold,
        _ => (),
    }
    if a.resume == Resume::Unknown || a.reboot.is_some_and(|(m, _)| m.dispatching) {
        return Step::Reconcile;
    }
    let Some(b) = a.claimed else {
        return Step::Hold;
    };
    if !a.admitted || a.fresh != Some(b) {
        return Step::Hold;
    }
    if a.receipt == Some(Admission::NotSubmitted) && a.reboot.is_some() {
        return Step::Hold;
    }
    if a.receipt == Some(Admission::NotSubmitted) {
        if !a.busy_writer || !caps.cold_busy_queue {
            return Step::Hold;
        }
        return match a.queued_continuation {
            None => Step::ReadInbox,
            Some(true) => Step::Settle(Admission::Pending),
            Some(false) => Step::Enqueue,
        };
    }
    if let Some((m, generation)) = a.reboot
        && (!caps.cold_interrupted_recovery
            || m.generation != generation
            || m.turn != b.turn
            || b.input != Input::Message(&m.message)
            || m.input != reboot_input(b.source.session, b.turn, &m.message))
    {
        return Step::Hold;
    }
    if !a.recovery && a.reboot.is_none() && a.handoff == Handoff::Check {
        return Step::Rollover;
    }
    match a.resume {
        Resume::Needed => Step::Resume,
        Resume::Archived if a.can_restore => Step::Unarchive,
        Resume::Restored => Step::ResumeRestored,
        Resume::Ready => Step::Send {
            input_id: match (caps.cold_interrupted_recovery, b.input) {
                (true, Input::Continuation { root, activity }) => {
                    Some(continuation_input(b.source.session, b.turn, root, activity))
                }
                _ => a.reboot.map(|(m, _)| m.input.clone()),
            },
        },
        _ => Step::Hold,
    }
}
