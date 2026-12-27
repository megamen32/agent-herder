//! Who should be woken about new letters. Pure: the folded channel and the
//! clock in, the wakes to deliver out.

use super::address::{Standing, holder_of, role_of, role_wait, standing};
use super::decide::unread_for;
use super::model::{Channel, Member, Post};
use super::session::canonical;
use super::tag::Tag;
use crate::application::coordination::first_answer::{askable, is_answered};
use crate::application::claude_web_parent::session_refused;
use std::collections::{BTreeMap, BTreeSet};

/// A member that was told of a letter but has not read it is woken again only
/// for a newer letter and not sooner than this. That holds back only letters
/// which are too long for the notice, since it can merely name them again.
pub const REWAKE_MS: i64 = 60 * 60 * 1000;

/// Letter text in one notice, in characters.
pub const FULL_CHARS: usize = 4096;

/// Delays after a failed delivery; then the wake is given up and recorded.
const RETRY_MS: [i64; 5] = [60_000, 300_000, 900_000, 1_800_000, 3_600_000];

/// The delivery code for "it may have been sent".
pub const OUTCOME_UNKNOWN: &str = "outcome_unknown";

/// Letters that need not wake their reader now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waits {
    /// When the oldest of them was written.
    pub since_ms: i64,
    /// Nobody waits for any of them, so they do not start a turn even in a
    /// chat that is still warm.
    pub news: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wake {
    pub member: String,
    pub session: String,
    /// The newest letter this wake covers.
    pub up_to: u64,
    /// Letters handed to the harness by this wake.
    pub given: Vec<u64>,
    /// When an unconfirmed wake was written.
    pub unconfirmed_at_ms: Option<i64>,
    /// The exact request key used by that unconfirmed wake.
    pub request_key: Option<String>,
    /// The letters themselves, oldest first.
    pub letters: Vec<Post>,
    /// Roles whose term is over and that a letter in this wake addresses.
    pub lapsed: Vec<String>,
    /// Every role a letter in this wake addresses.
    pub roles: Vec<String>,
    /// Set if all letters can wait for a better moment (`mailbox_cold`).
    pub waits: Option<Waits>,
    /// Questions that a cheap model may try first (`first_answer`).
    pub asks: Vec<u64>,
}

/// A letter calls for `me` when it names `me`, or answers `me` without naming
/// anyone. A letter to everyone wakes nobody: a busy topic must not start a
/// turn in every session that joined it.
pub fn calls_for(channel: &Channel, post: &Post, me: &str) -> bool {
    if !post.to.is_empty() {
        return post
            .to
            .iter()
            .any(|to| to == me || holder_of(channel, to).as_deref() == Some(me));
    }
    post.reply_to.is_some_and(|seq| {
        channel
            .posts
            .iter()
            .any(|known| known.seq == seq && known.from == me)
    })
}

pub fn due_wakes(channel: &Channel, now_ms: i64) -> Vec<Wake> {
    let sessions = by_session(channel);
    channel
        .members
        .values()
        .filter_map(|member| {
            let session = member.session.as_deref().filter(|s| !s.is_empty())?;
            let me = member.from.as_str();
            let sharing = sessions.get(&canonical(session)).map_or(&[][..], Vec::as_slice);
            let (woken, woken_at) = channel.woken.get(me).copied().unwrap_or((0, 0));
            let given = channel.given.get(me);
            let (told, letters): (Vec<&Post>, Vec<&Post>) = unread_for(channel, me, now_ms)
                .into_iter()
                .filter(|post| calls_for(channel, post, me))
                .filter(|post| is_first(channel, sharing, post, me))
                .partition(|post| role_wait(channel, me, post.seq).unwrap_or(post.seq <= woken));
            let refused = channel.refused.get(me);
            // Not in any notice so far; a letter in an unconfirmed one may have arrived.
            let ungiven: Vec<&Post> = told
                .into_iter()
                .filter(|post| !given.is_some_and(|given| given.contains_key(&post.seq)))
                .collect();
            let shown = letters.iter().any(|post| post.text.chars().count() <= FULL_CHARS);
            if refused.is_none() && !shown && !ungiven.is_empty() && now_ms < woken_at.saturating_add(REWAKE_MS) {
                return None;
            }
            let up_to = letters.last()?.seq;
            // The refused letters go again; those an earlier notice covered do not.
            let again = ungiven.into_iter().filter(|post| refused.is_some_and(|refusal| post.seq > refusal.after));
            let letters: Vec<&Post> = again.chain(letters).collect();
            let addressed = addressed_roles(channel, &letters);
            let lapsed = addressed
                .iter()
                .filter(|role| {
                    channel
                        .addresses
                        .get(*role)
                        .is_some_and(|a| a.holder.as_deref() == Some(me) && standing(a, now_ms) == Standing::Lapsed)
                })
                .cloned()
                .collect();
            let waits = waits(channel, me, &letters);
            let asks = askable(channel, &letters, |post| can_wait(channel, me, post));
            let given = channel.given.get(me).map(|given| given.iter().filter_map(|(seq, sure)| (!*sure).then_some(*seq)).collect()).unwrap_or_default();
            let unconfirmed_at_ms = (!given.is_empty()).then(|| channel.woken.get(me).map(|(_, at)| *at)).flatten();
            let request_key = channel.wake_keys.get(me).map(|(key, _)| key.clone());
            Some(Wake {
                member: me.into(),
                session: session.into(),
                up_to,
                given,
                unconfirmed_at_ms,
                request_key,
                letters: letters.into_iter().cloned().collect(),
                lapsed,
                roles: addressed,
                waits,
                asks,
            })
        })
        .collect()
}

/// Whether `post` answers a letter of `me` that was more than news. Then `me`
/// may be waiting for it, whatever its tag: "I start after your report".
fn awaited(channel: &Channel, me: &str, post: &Post) -> bool {
    let mut answered = channel.posts.iter().filter(|known| Some(known.seq) == post.reply_to && known.from == me);
    answered.any(|known| !known.tag.is_some_and(Tag::folds))
}

pub fn can_wait(channel: &Channel, me: &str, post: &Post) -> bool {
    is_news(channel, me, post) || (post.tag.is_some_and(Tag::can_wait) && !awaited(channel, me, post))
}

/// A report or a log nobody waits for, or a question that is answered already.
fn is_news(channel: &Channel, me: &str, post: &Post) -> bool {
    let settled = post.tag == Some(Tag::Question) && is_answered(channel, post.seq);
    settled || (post.tag.is_some_and(Tag::folds) && !awaited(channel, me, post))
}

/// `None` when a letter cannot wait or nobody knows how long it already does.
fn waits(channel: &Channel, me: &str, letters: &[&Post]) -> Option<Waits> {
    let written = |post: &&Post| chrono::DateTime::parse_from_rfc3339(post.at.as_deref()?).ok();
    if !letters.iter().all(|post| can_wait(channel, me, post)) {
        return None;
    }
    let times: Option<Vec<i64>> = letters.iter().map(|post| Some(written(post)?.timestamp_millis())).collect();
    Some(Waits {
        since_ms: times?.into_iter().min()?,
        news: letters.iter().all(|post| is_news(channel, me, post)),
    })
}

/// Roles that the letters address, sorted and without repeats.
fn addressed_roles(channel: &Channel, letters: &[&Post]) -> Vec<String> {
    let roles: BTreeSet<String> = letters
        .iter()
        .flat_map(|post| post.to.iter())
        .filter_map(|to| role_of(channel, to).map(str::to_owned))
        .collect();
    roles.into_iter().collect()
}

/// Whether a letter names a role that `member` holds.
fn holds_addressed(channel: &Channel, member: &Member, post: &Post) -> bool {
    post.to
        .iter()
        .any(|to| role_of(channel, to).is_some() && holder_of(channel, to).as_deref() == Some(member.from.as_str()))
}

/// Of the members that share a session, the one that is woken for a letter: the
/// holder of a role it addresses, else the first. One letter, one session, once.
fn is_first(channel: &Channel, sharing: &[&Member], post: &Post, me: &str) -> bool {
    if sharing.len() < 2 {
        return true;
    }
    let called = || {
        let members = sharing.iter().filter(|member| member.from != post.from);
        members.filter(|member| calls_for(channel, post, &member.from))
    };
    let first = called().find(|member| holds_addressed(channel, member, post)).or_else(|| called().next());
    first.is_none_or(|member| member.from == me)
}

/// Members by the session that a letter to them wakes.
fn by_session(channel: &Channel) -> BTreeMap<String, Vec<&Member>> {
    let mut sessions: BTreeMap<String, Vec<&Member>> = BTreeMap::new();
    for member in channel.members.values() {
        if let Some(session) = member.session.as_deref().filter(|s| !s.is_empty()) {
            sessions.entry(canonical(session)).or_default().push(member);
        }
    }
    sessions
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
