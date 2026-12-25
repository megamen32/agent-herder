//! Who should be woken about new letters. Pure: the folded channel and the
//! clock in, the wakes to deliver out.

use super::decide::unread_for;
use super::model::{Channel, Post};
use crate::application::claude_web_parent::session_refused;

/// A member that was told of a letter but has not read it is woken again only
/// for a newer letter and not sooner than this. A letter sent in full holds
/// nothing back.
pub const REWAKE_MS: i64 = 60 * 60 * 1000;

/// Delays after a failed delivery; then the wake is given up and recorded.
const RETRY_MS: [i64; 5] = [60_000, 300_000, 900_000, 1_800_000, 3_600_000];

/// The delivery code for "it may have been sent".
pub const OUTCOME_UNKNOWN: &str = "outcome_unknown";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wake {
    pub member: String,
    pub session: String,
    /// The newest letter this wake covers.
    pub up_to: u64,
    /// The letters themselves, oldest first.
    pub letters: Vec<Post>,
}

/// A letter calls for `me` when it names `me`, or answers `me` without naming
/// anyone. A letter to everyone wakes nobody: a busy topic must not start a
/// turn in every session that joined it.
pub fn calls_for(channel: &Channel, post: &Post, me: &str) -> bool {
    if !post.to.is_empty() {
        return post.to.iter().any(|to| to == me);
    }
    post.reply_to.is_some_and(|seq| {
        channel
            .posts
            .iter()
            .any(|known| known.seq == seq && known.from == me)
    })
}

pub fn due_wakes(channel: &Channel, now_ms: i64) -> Vec<Wake> {
    channel
        .members
        .values()
        .filter_map(|member| {
            let session = member.session.as_deref().filter(|s| !s.is_empty())?;
            let me = member.from.as_str();
            let (woken, woken_at) = channel.woken.get(me).copied().unwrap_or((0, 0));
            let given = channel.given.get(me);
            let (told, letters): (Vec<&Post>, Vec<&Post>) = unread_for(channel, me, now_ms)
                .into_iter()
                .filter(|post| calls_for(channel, post, me))
                .partition(|post| post.seq <= woken);
            let waits = told.iter().any(|post| !given.is_some_and(|given| given.contains_key(&post.seq)));
            if waits && now_ms < woken_at.saturating_add(REWAKE_MS) {
                return None;
            }
            let up_to = letters.last()?.seq;
            Some(Wake {
                member: me.into(),
                session: session.into(),
                up_to,
                letters: letters.into_iter().cloned().collect(),
            })
        })
        .collect()
}

/// Failed deliveries of one member's wake so far, and when to try again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pending {
    pub failures: usize,
    pub retry_at_ms: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Write the wake line, with the reason when it did not surely arrive.
    Record(Option<String>),
    Retry(Pending),
}

pub fn may_try(pending: Option<Pending>, now_ms: i64) -> bool {
    pending.is_none_or(|pending| now_ms >= pending.retry_at_ms)
}

/// What to do after a delivery attempt. An unknown outcome may have arrived,
/// so it is recorded and never sent again; a refusal is retried with growing
/// pauses and then given up, at once when the session itself is closed.
pub fn after_delivery(pending: Option<Pending>, outcome: Result<(), &str>, now_ms: i64) -> Step {
    let reason = match outcome {
        Ok(()) => return Step::Record(None),
        Err(reason) => reason,
    };
    let failures = pending.unwrap_or_default().failures;
    match RETRY_MS.get(failures) {
        Some(delay) if reason != OUTCOME_UNKNOWN && !session_refused(reason) => Step::Retry(Pending {
            failures: failures + 1,
            retry_at_ms: now_ms.saturating_add(*delay),
        }),
        _ => Step::Record(Some(reason.into())),
    }
}

#[cfg(test)]
#[path = "wake_tests.rs"]
mod tests;
