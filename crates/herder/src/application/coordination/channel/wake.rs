//! Who should be woken about new letters. Pure: the folded channel and the
//! clock in, the wakes to deliver out.

use super::attend::{Finished, Work};
use super::address::{Standing, holder_of, role_of, role_wait, standing};
use super::decide::{PostDecision, PostInput, decide_post, key_hash, unread_for};
use super::deferred::HERDER;
use super::gather::{carried, gathered_since, gathers};
use super::model::{Channel, Kind, Member, Post};
use super::session::canonical;
use super::tag::Tag;
use crate::application::coordination::first_answer::{askable, is_answered};
use crate::application::coordination::handover::handed;
use crate::application::coordination::letter_judge::{is_later, judged};
use crate::application::claude_web_parent::session_refused;
use std::collections::{BTreeMap, BTreeSet};

/// Letter text in one notice, in characters: the longest letter that
/// `mailbox_post` takes fits. A long letter costs its reader far less than one
/// more call, or a second letter with what the first left out.
pub const FULL_CHARS: usize = super::model::MAX_TEXT_BYTES;

/// Delays after a failed delivery; then the wake is given up and recorded.
const RETRY_MS: [i64; 5] = [60_000, 300_000, 900_000, 1_800_000, 3_600_000];

/// The delivery code for "it may have been sent".
pub const OUTCOME_UNKNOWN: &str = "outcome_unknown";

/// Letters that need not wake their reader now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waits {
    /// When the oldest of them was written.
    pub since_ms: i64,
    /// None of them wakes anyone, not even a chat that is still warm. `false`:
    /// questions that a cheap model may try while the chat is cold.
    pub news: bool,
    /// When the first item letter was written; item letters gather together.
    pub gathered_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wake {
    pub member: String,
    pub session: String,
    /// The newest letter this wake covers.
    pub up_to: u64,
    /// The letters themselves, oldest first.
    pub letters: Vec<Post>,
    /// Roles whose term is over and that a letter in this wake addresses.
    pub lapsed: Vec<String>,
    /// Every role a letter in this wake addresses.
    pub roles: Vec<String>,
    /// Set if all letters can wait for a better moment (`mailbox_cold`).
    pub waits: Option<Waits>,
    /// What a cheap model is asked about first: questions it may answer
    /// (`first_answer`), or important letters it judges (`letter_judge`).
    pub asks: Vec<u64>,
    /// Set if the member has no work in hand (`attend`): then it is woken only
    /// for what nobody else can answer.
    pub finished: Option<Finished>,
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

/// The wakes of a topic, as if every member had work in hand.
pub fn due_wakes(channel: &Channel, now_ms: i64) -> Vec<Wake> {
    wakes_for(channel, &Work::default(), now_ms)
}

/// `work` is what all topics together say about who works.
pub fn wakes_for(channel: &Channel, work: &Work, now_ms: i64) -> Vec<Wake> {
    let sessions = by_session(channel);
    channel
        .members
        .values()
        .filter_map(|member| {
            let session = member.session.as_deref().filter(|s| !s.is_empty())?;
            let me = member.from.as_str();
            let sharing = sessions.get(&canonical(session)).map_or(&[][..], Vec::as_slice);
            let woken = channel.woken.get(me).map_or(0, |(up_to, _)| *up_to);
            let given = channel.given.get(me);
            let (told, letters): (Vec<&Post>, Vec<&Post>) = unread_for(channel, me, now_ms)
                .into_iter()
                .filter(|post| calls_for(channel, post, me))
                .filter(|post| !(post.tag == Some(Tag::Report) && post.from == HERDER
                    && post.via.as_deref() == Some(super::READ_ONLY_REPORT_VIA)))
                .filter(|post| is_first(channel, sharing, post, me))
                .partition(|post| role_wait(channel, me, post.seq).unwrap_or(post.seq <= woken));
            let refused = channel.refused.get(me);
            // Not in any notice so far; a letter in an unconfirmed one may have arrived.
            let ungiven: Vec<&Post> = told
                .into_iter()
                .filter(|post| !given.is_some_and(|given| given.contains_key(&post.seq)))
                .collect();
            let up_to = letters.last()?.seq;
            // The refused letters go again; those an earlier notice covered do not.
            let again = ungiven.into_iter().filter(|post| refused.is_some_and(|refusal| post.seq > refusal.after));
            let letters = carried(channel, again.chain(letters).collect());
            letters.last()?;
            // What herder itself writes is what the member asked it for.
            let asked = letters.iter().any(|post| post.from == HERDER);
            let finished = work.finished(channel, member, now_ms).filter(|_| !asked);
            if finished.is_some() && letters.iter().all(|post| can_wait(channel, me, post)) {
                return None;
            }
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
            // A session without work in hand is woken only as before.
            let gathering = finished.is_none();
            let waits = waits(channel, me, &letters, gathering);
            let waiting = |post: &Post| can_wait(channel, me, post) || (gathering && gathers(post));
            let mut asks = askable(channel, &letters, waiting);
            // Without work in hand it would never come to what waits for it.
            if asks.is_empty() && finished.is_none() {
                asks = judged(channel, &letters, waiting);
            }
            Some(Wake {
                member: me.into(),
                session: session.into(),
                up_to,
                letters: letters.into_iter().cloned().collect(),
                lapsed,
                roles: addressed,
                waits,
                asks,
                finished,
            })
        })
        .collect()
}

/// Whether `post` answers a question of `me`, who stands still until then.
fn awaited(channel: &Channel, me: &str, post: &Post) -> bool {
    let mut answered = channel.posts.iter().filter(|known| Some(known.seq) == post.reply_to && known.from == me);
    answered.any(|known| known.tag == Some(Tag::Question))
}

/// The owner, 28.12: only a breakage and a question that stops somebody's work
/// wake a chat, and the answer to such a question. Every other letter waits for
/// one of these, a letter without a tag as well.
pub fn can_wait(channel: &Channel, me: &str, post: &Post) -> bool {
    let wakes = match post.tag {
        Some(Tag::Important) => true,
        Some(Tag::Question) => !is_answered(channel, post.seq),
        Some(Tag::Report | Tag::Log) | None => false,
    };
    handed(channel, me, post.seq) || is_later(channel, me, post.seq) || (!wakes && !awaited(channel, me, post))
}

/// `None` when a letter cannot wait or nobody knows how long it already does.
/// `gathering`: letters about items wait for each other.
fn waits(channel: &Channel, me: &str, letters: &[&Post], gathering: bool) -> Option<Waits> {
    let written = |post: &&Post| chrono::DateTime::parse_from_rfc3339(post.at.as_deref()?).ok();
    if !letters.iter().all(|post| can_wait(channel, me, post) || (gathering && gathers(post))) {
        return None;
    }
    let times: Option<Vec<i64>> = letters.iter().map(|post| Some(written(post)?.timestamp_millis())).collect();
    let gathered = letters.iter().filter(|post| gathering && gathers(post)).copied().collect::<Vec<_>>();
    Some(Waits {
        since_ms: times?.into_iter().min()?,
        news: true,
        gathered_ms: gathered_since(&gathered),
    })
}

impl Wake {
    /// The letters that a cheap model is asked about, when it is to judge them.
    pub fn to_judge(&self) -> Vec<&Post> {
        let asked = self.letters.iter().filter(|post| self.asks.contains(&post.seq));
        asked.filter(|post| post.tag == Some(Tag::Important)).collect()
    }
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

/// Refused for about 20 minutes. Also true for the refusal after that, in case
/// the first letter about it could not be written; its nonce keeps it single.
pub fn tell_unreachable(step: &Step) -> bool {
    matches!(step, Step::Retry(pending) if pending.failures >= 4)
}

pub fn may_try(pending: Option<Pending>, now_ms: i64) -> bool {
    pending.is_none_or(|pending| now_ms >= pending.retry_at_ms)
}

/// The scoped delivery boundary emits this reason only with effect=none.
/// Retrying the same policy-denied wake does not establish an allowed account.
fn account_policy_refused(reason: &str) -> bool {
    reason.starts_with("account_not_allowed: ")
        || reason.starts_with("adapter_refused: account_not_allowed: ")
}

/// What to do after a delivery attempt. An unknown outcome may have arrived,
/// so it is recorded and never sent again; a refusal is retried with growing
/// pauses and then given up, at once when the session is closed or the
/// project's account policy refuses delivery.
pub fn after_delivery(pending: Option<Pending>, outcome: Result<(), &str>, now_ms: i64) -> Step {
    let reason = match outcome {
        Ok(()) => return Step::Record(None),
        Err(reason) => reason,
    };
    let failures = pending.unwrap_or_default().failures;
    match RETRY_MS.get(failures) {
        Some(delay) if reason != OUTCOME_UNKNOWN && !session_refused(reason) && !account_policy_refused(reason) => Step::Retry(Pending {
            failures: failures + 1,
            retry_at_ms: now_ms.saturating_add(*delay),
        }),
        _ => Step::Record(Some(reason.into())),
    }
}

/// Called only when recording the final outcome. A refused letter can ride
/// along on a later wake, so the nonce excludes the batch, time and reason.
pub fn failure_lines(channel: &Channel, wake: &Wake, failed: Option<&str>, now_ms: i64) -> Vec<String> {
    let Some(reason) = failed else { return vec![] };
    let member = &wake.member;
    let why = match reason.trim() {
        OUTCOME_UNKNOWN => "unconfirmed; delivery may have succeeded".to_owned(),
        "" => "session refused the wake".to_owned(),
        reason => reason.chars().take(160).map(|c| if c.is_control() { ' ' } else { c }).collect(),
    };
    let at = super::super::timestamp(now_ms);
    let given = channel.given.get(member);
    let read = channel.read.get(member).copied().unwrap_or_default();
    wake.letters.iter().filter_map(|post| {
        if post.from == HERDER || post.seq <= read || can_wait(channel, member, post)
            || given.and_then(|seen| seen.get(&post.seq)) == Some(&true)
        {
            return None;
        }
        let nonce = format!("wake-failure:{}:{}", post.seq, key_hash(member));
        let text = format!("Letter #{}: could not confirm waking {member}: {why}.", post.seq);
        let input = PostInput {
            from: HERDER,
            text: &text,
            kind: Kind::Message,
            tag: Some(Tag::Important),
            to: vec![post.from.clone()],
            reply_to: None,
            paths: vec![],
            ttl_ms: None,
            nonce: Some(&nonce),
            via: Some("wake-failure"),
            verified: false,
        };
        match decide_post(channel, input, now_ms, &at, &nonce) {
            Ok(PostDecision::Append { line, .. }) => Some(line),
            _ => None,
        }
    }).collect()
}

#[cfg(test)]
#[path = "wake_tests.rs"]
mod tests;
