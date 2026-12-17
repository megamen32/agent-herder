//! Quota decisions for one registry key. Apply transitions under the store's CAS;
//! persist the claim before rereading native state. Only the winner owns a Ticket.
#[cfg(test)]
mod tests;
use super::launcher_identity::{Admission, SendFacts, admission};
use super::launcher_models::{Mode, candidates, first_attempt};
use crate::domain::harness_caps::HarnessCaps;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind<'a> {
    Quota,
    Provider,
    RateLimit429,
    Cohort {
        authorization: &'a str,
        completed: i64,
    },
    Continuation {
        authorization: &'a str,
        native: &'a str,
        token: &'a str,
        terminal_at: i64,
    },
}

/// Normalized failed, non-cancelled native turn. For cohorts input is the
/// assistant message; for continuation turn is the last failed idle event.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Proof<'a> {
    pub kind: Kind<'a>,
    pub turn: &'a str,
    pub input: &'a str,
    pub route: &'a str,
}

#[derive(Clone, Copy)]
pub struct Read<'a> {
    pub snapshot: Option<&'a NativeSnapshot<'a>>,
    pub session: &'a str,
    pub cwd: &'a str,
    pub harness: &'a str,
    pub caps: &'a HarnessCaps,
    pub model: &'a str,
    pub proof: Proof<'a>,
    pub completed: i64,
    /// Fresh idle/error root, lifecycle, permission, human stop, question,
    /// process wait and admission checks all passed. Missing checks fail closed.
    pub safe: bool,
    pub wait: bool,
    pub fallback: bool,
    /// Native catalog intersected with project policy.
    pub allowed: &'a [&'a str],
}

/// Facts from native reads. Missing or malformed responses yield
/// no snapshot. Token covers the ordered metadata projection, never user text.
pub struct NativeSnapshot<'a> {
    pub session: &'a str,
    pub cwd: &'a str,
    pub model: &'a str,
    pub outcome: &'a str,
    pub active: Option<&'a str>,
    pub permissions: usize,
    pub inbox: usize,
    pub latest_actor: &'a str,
    pub message: &'a str,
    pub input: &'a str,
    pub user_at: i64,
    pub failed_event: &'a str,
    pub terminal_at: i64,
    pub token: &'a str,
}

fn reread(r: Read, s: &NativeSnapshot) -> bool {
    let Kind::Continuation {
        native,
        token,
        terminal_at,
        ..
    } = r.proof.kind
    else {
        return false;
    };
    r.caps.quota_operator
        && (s.session, s.cwd, s.model) == (r.session, r.cwd, r.proof.route)
        && r.model == s.model
        && s.outcome == "failed"
        && matches!(s.active, None | Some("idle"))
        && s.permissions == 0
        && s.inbox == 0
        && s.latest_actor == "user"
        && s.message == native
        && s.input == r.proof.input
        && s.failed_event == r.proof.turn
        && s.terminal_at >= s.user_at
        && s.terminal_at == terminal_at
        && s.token == token
        && !token.is_empty()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Waiting,
    Dispatching,
    Unconfirmed,
    Accepted,
    Unknown,
    Rejected,
    Changed,
    Exhausted,
    Capped,
}

#[derive(Clone)]
pub struct Record<'a> {
    scope: (&'a str, &'a str, &'a str),
    proof: Proof<'a>,
    pub revision: u64,
    pub phase: Phase,
    pub attempts: u32,
    pub models: Vec<&'a str>,
    index: usize,
    repeat_original: bool,
    pub due: i64,
    pub key: Option<Key>,
    pub native: Option<String>,
    pub turn: Option<String>,
    pub history: Vec<Record<'a>>,
}

fn valid(p: Proof, r: Read, now: i64) -> bool {
    if !r.safe
        || p != r.proof
        || !(r.caps.quota_wait || r.caps.quota_fallback || r.caps.quota_operator)
        || [r.session, r.cwd, r.model, p.turn, p.input, p.route]
            .iter()
            .any(|v| v.trim().is_empty())
    {
        return false;
    }
    match p.kind {
        Kind::Quota => r.wait && r.caps.quota_wait || r.fallback && r.caps.quota_fallback,
        Kind::RateLimit429 => r.caps.quota_retry_429 && r.caps.quota_wait && r.wait,
        Kind::Provider => {
            r.caps.quota_operator
                && r.fallback
                && (0..=86_400_000).contains(&now.saturating_sub(r.completed))
        }
        Kind::Cohort { authorization, .. } | Kind::Continuation { authorization, .. } => {
            r.caps.quota_operator
                && (8..=256).contains(&authorization.len())
                && authorization.as_bytes()[0].is_ascii_alphanumeric()
                && authorization
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
                && match p.kind {
                    Kind::Cohort { completed, .. } => completed == r.completed,
                    Kind::Continuation { native, .. } => {
                        !native.is_empty() && r.snapshot.is_some_and(|s| reread(r, s))
                    }
                    _ => false,
                }
        }
    }
}

/// None means no write (including duplicate enrollment). Cohort enrollment
/// opts into wait; a continuation never changes independent session settings.
pub fn enroll<'a>(
    old: Option<&Record<'a>>,
    p: Proof<'a>,
    r: Read<'a>,
    configured: &[&'a str],
    reset: Option<i64>,
    now: i64,
) -> Option<Record<'a>> {
    let scope = (r.harness, r.session, r.cwd);
    if !valid(p, r, now) || old.is_some_and(|o| o.scope != scope || o.proof == p) {
        return None;
    }
    let mut history = old.map(|o| o.history.clone()).unwrap_or_default();
    let mut attempts = 0;
    let mode = match p.kind {
        Kind::Continuation {
            authorization,
            native,
            ..
        } => {
            let o = old?;
            let Kind::Cohort {
                authorization: prior,
                ..
            } = o.proof.kind
            else {
                return None;
            };
            if authorization == prior
                || !matches!(o.phase, Phase::Accepted | Phase::Unknown)
                || o.key.as_ref()?.input != p.input
                || o.native.as_deref() != Some(native)
                || o.models[o.index] != p.route
            {
                return None;
            }
            let mut archived = o.clone();
            archived.history.clear();
            history.push(archived);
            if history.len() > 16 {
                history.remove(0);
            }
            Mode::Continuation
        }
        Kind::Cohort { .. } => {
            if old.is_some_and(|o| {
                !matches!(
                    o.phase,
                    Phase::Rejected | Phase::Changed | Phase::Exhausted | Phase::Capped
                )
            }) {
                return None;
            }
            Mode::Cohort
        }
        _ => {
            if let Some(o) = old {
                if (o.proof.turn, o.proof.input) == (p.turn, p.input)
                    || matches!(o.phase, Phase::Dispatching | Phase::Unconfirmed)
                {
                    return None;
                }
                if p.kind == Kind::RateLimit429 && o.proof.kind == Kind::RateLimit429 {
                    attempts = o.attempts;
                }
            }
            if p.kind == Kind::Provider {
                Mode::ProviderFailure
            } else if r.wait && r.caps.quota_wait {
                Mode::Wait
            } else {
                Mode::Fallback
            }
        }
    };
    let routes = [p.route, r.model];
    let current = if matches!(mode, Mode::Cohort | Mode::ProviderFailure) {
        &routes[..]
    } else {
        &routes[..1]
    };
    let fallback =
        if matches!(mode, Mode::Wait | Mode::Fallback) && (!r.caps.quota_fallback || !r.fallback) {
            &[][..]
        } else {
            configured
        };
    let models = candidates(
        fallback,
        current,
        mode,
        r.caps.quota_continuation_prefix.as_deref(),
    );
    if models.is_empty()
        || matches!(mode, Mode::Cohort | Mode::Continuation)
            && !models.iter().any(|m| r.allowed.contains(m))
    {
        return None;
    }
    Some(Record {
        scope,
        proof: p,
        revision: old.map_or(0, |o| o.revision).checked_add(1)?,
        phase: if attempts >= 2 {
            Phase::Capped
        } else {
            Phase::Waiting
        },
        attempts,
        models,
        index: 0,
        repeat_original: mode == Mode::Wait && p.kind == Kind::Quota,
        due: first_attempt(mode, reset, now),
        key: None,
        native: None,
        turn: None,
        history,
    })
}

#[derive(Clone, PartialEq, Eq)]
pub struct Key {
    scope: (String, String, String),
    pub input: String,
    revision: u64,
    claimed: i64,
}
pub struct Ticket(Key);

fn matches(q: &Record, r: Read, now: i64) -> bool {
    q.scope == (r.harness, r.session, r.cwd)
        && valid(q.proof, r, now)
        && r.model == q.models[q.index]
        && r.allowed.contains(&r.model)
        && (!matches!(q.proof.kind, Kind::Cohort { .. }) || r.wait)
}

pub fn claim(q: &mut Record, revision: u64, r: Read, nonce: &str, now: i64) -> Option<Ticket> {
    if q.phase != Phase::Waiting
        || q.revision != revision
        || now < q.due
        || !matches(q, r, now)
        || nonce.trim().is_empty()
    {
        return None;
    }
    let key = Key {
        scope: (r.harness.into(), r.session.into(), r.cwd.into()),
        input: format!("herder-quota:{nonce}"),
        revision: revision.checked_add(1)?,
        claimed: now,
    };
    if key.input == q.proof.input || key.revision == u64::MAX {
        return None;
    }
    q.attempts = q.attempts.checked_add(1)?;
    q.revision = key.revision;
    q.key = Some(key.clone());
    q.phase = Phase::Dispatching;
    Some(Ticket(key))
}

/// Called only after committing the claim. Read failures also consume the ticket.
pub fn after_commit<'a>(
    q: &mut Record,
    ticket: Ticket,
    read: impl FnOnce() -> Option<Read<'a>>,
    now: i64,
) -> Option<Key> {
    dispatch(q, ticket, read(), now)
}

fn dispatch<'a>(
    q: &mut Record,
    ticket: Ticket,
    fresh: impl Into<Option<Read<'a>>>,
    now: i64,
) -> Option<Key> {
    if q.phase != Phase::Dispatching || q.key.as_ref() != Some(&ticket.0) {
        return None;
    }
    if !fresh.into().is_some_and(|r| matches(q, r, now)) {
        q.phase = Phase::Changed;
        q.revision += 1;
        return None;
    }
    Some(ticket.0)
}

/// An inconclusive receipt lookup must not invalidate the original sender's CAS.
pub fn unconfirmed(q: &mut Record, key: &Key, now: i64) -> bool {
    if q.phase != Phase::Dispatching
        || q.key.as_ref() != Some(key)
        || now.saturating_sub(key.claimed) < 30_000
    {
        return false;
    }
    q.phase = Phase::Unconfirmed;
    true
}

pub fn settle(q: &mut Record, key: &Key, f: &SendFacts, explicit_quota: bool, now: i64) -> bool {
    if !matches!(q.phase, Phase::Dispatching | Phase::Unconfirmed)
        || q.key.as_ref() != Some(key)
        || q.revision != key.revision
    {
        return false;
    }
    q.revision += 1;
    q.phase = match admission(f) {
        Admission::Accepted | Admission::Pending => {
            q.native = f.native_input_message_id.map(str::to_owned);
            q.turn = f.turn_id.map(str::to_owned);
            Phase::Accepted
        }
        Admission::Unknown => Phase::Unknown,
        Admission::NotSubmitted if explicit_quota => {
            q.key = None;
            if q.index + 1 == q.models.len() && !q.repeat_original {
                Phase::Exhausted
            } else {
                q.index = (q.index + 1).min(q.models.len() - 1);
                q.due = now.saturating_add(30_000 << (q.attempts - 1).min(3));
                Phase::Waiting
            }
        }
        Admission::NotSubmitted => Phase::Rejected,
    };
    true
}
