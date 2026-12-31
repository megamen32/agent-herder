//! Whether a session still has work in hand, over all topics. It gets letters
//! while it has: it took or filed an item that is not closed, or it wrote
//! something, less than a day ago. Nobody has to unsubscribe: closing the last
//! item ends it, and so does a day without a move. Pure.

use super::address::{COORDINATOR, Standing, standing};
use super::deferred::{HOLD_MS, parse_due};
use super::goal::Goal;
use super::model::{Channel, Member};
use super::session::canonical;
use super::tag::Tag;
use crate::application::claude_web_parent::session_refused;
use std::collections::BTreeMap;

/// A closed item is followed by a report on it, which is no new work.
const AFTERWORD_MS: i64 = 60 * 60 * 1000;

/// Whoever filed an item checks its result: for so long after somebody else
/// closed it, the letters about it are for the author and for nobody else.
const CHECKS_MS: i64 = 6 * 60 * 60 * 1000;

/// When a session last showed that it works, and when it last finished.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Signs {
    /// The last move of an open item in its hands, or filed by it.
    holds: Option<i64>,
    /// Its last letter; one that needs no answer counts an hour earlier.
    said: Option<i64>,
    /// The last item it closed, and the topic of that item.
    closed: Option<(i64, String)>,
    /// When somebody else last closed an item that it filed.
    results: Option<i64>,
    /// The end of its longest role: a coordinator works as long as it is one.
    role: Option<i64>,
}

impl Signs {
    fn join(self, other: &Self) -> Self {
        Self {
            holds: self.holds.max(other.holds),
            said: self.said.max(other.said),
            closed: self.closed.max(other.closed.clone()),
            results: self.results.max(other.results),
            role: self.role.max(other.role),
        }
    }

    fn at_work(&self, now_ms: i64) -> bool {
        let fresh = |at: Option<i64>| at.is_some_and(|at| now_ms.saturating_sub(at) < HOLD_MS);
        let closed = self.closed.as_ref().map(|(at, _)| *at);
        let unknown = *self == Self::default();
        let speaks = fresh(self.said) && self.said > closed;
        let checks = self.results.is_some_and(|at| now_ms.saturating_sub(at) < CHECKS_MS);
        unknown || checks || self.role.is_some_and(|until| now_ms < until) || fresh(self.holds) || speaks
    }
}

/// What one topic, or all of them, say about who works.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// By session, or by member id where the topic knows no session.
    signs: BTreeMap<String, Signs>,
    /// The coordinator of each topic that has one, and the end of its term.
    leads: BTreeMap<String, (String, i64)>,
}

/// What is known about a session that has nothing in hand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Finished {
    /// The coordinator of the project it worked for last, as a mail address.
    pub lead: Option<String>,
    /// The session of that coordinator, or its member id where none is known.
    pub lead_is: Option<String>,
}

/// The session of a member, or its id where the topic knows no session.
pub fn key(channel: &Channel, id: &str) -> String {
    let session = channel.members.get(id).and_then(|member| member.session.as_deref());
    session.filter(|session| !session.is_empty()).map_or_else(|| id.to_owned(), canonical)
}

/// Work without a readable time counts as fresh: when in doubt, letters come.
fn moved(goal: &Goal) -> i64 {
    goal.at.as_deref().and_then(parse_due).unwrap_or(i64::MAX)
}

impl Work {
    pub fn of(topic: &str, channel: &Channel) -> Self {
        let mut work = Self::default();
        let mut sign_at = |address: String, signs: Signs| {
            let known = work.signs.entry(address).or_default();
            *known = std::mem::take(known).join(&signs);
        };
        let own = channel.goals.values().map(|goal| {
            (goal.session.as_deref().map_or_else(|| key(channel, &goal.from), canonical), goal)
        });
        let shared = channel.tasks.values().filter_map(|task| Some((key(channel, task.assignee.as_deref()?), &task.goal)));
        for (address, goal) in own.chain(shared) {
            let at = moved(goal);
            sign_at(address, match goal.state.open() {
                true => Signs { holds: Some(at), ..Signs::default() },
                false => Signs { closed: Some((at, topic.to_owned())), ..Signs::default() },
            });
        }
        let mut sign = |id: &str, signs| sign_at(key(channel, id), signs);
        for task in channel.tasks.values() {
            let (author, at) = (&task.goal.from, moved(&task.goal));
            // Closing names the closer; an item left without anybody may be anyone's.
            let others = task.assignee.as_deref().is_none_or(|who| key(channel, who) != key(channel, author));
            if task.goal.state.open() {
                sign(author, Signs { holds: Some(at), ..Signs::default() });
            } else if others {
                sign(author, Signs { results: Some(at), ..Signs::default() });
            }
        }
        // News of an item is what its followers asked for.
        for task in channel.tasks.values() {
            for id in &task.followers {
                sign(id, Signs { said: Some(moved(&task.goal)), ..Signs::default() });
            }
        }
        for post in &channel.posts {
            let at = post.at.as_deref().and_then(parse_due);
            // The letter herder sends about a closed item has the time of the closing.
            let early = if matches!(post.tag, Some(Tag::Question | Tag::Important)) { 0 } else { AFTERWORD_MS };
            sign(&post.from, Signs { said: at.map(|at| at - early), ..Signs::default() });
        }
        for member in channel.members.values() {
            let at = member.session_at.as_deref().or(member.at.as_deref()).and_then(parse_due);
            // Whoever declared an area is there to be offered its items.
            let offered = member.areas.as_ref().is_some_and(|areas| !areas.is_empty());
            sign(&member.from, Signs { said: at, holds: offered.then_some(i64::MAX), ..Signs::default() });
        }
        for (role, address) in &channel.addresses {
            if let (Some(holder), Some(until)) = (&address.holder, address.until_ms) {
                sign(holder, Signs { role: Some(until), ..Signs::default() });
                if role == COORDINATOR {
                    work.leads.insert(topic.to_owned(), (key(channel, holder), until));
                }
            }
        }
        work
    }

    pub fn join(mut self, other: &Self) -> Self {
        for (who, signs) in &other.signs {
            let known = self.signs.entry(who.clone()).or_default();
            *known = std::mem::take(known).join(signs);
        }
        self.leads.extend(other.leads.clone());
        self
    }

    /// `None` while `member` of `channel` works, or when nothing is known about anyone.
    pub fn finished(&self, channel: &Channel, member: &Member, now_ms: i64) -> Option<Finished> {
        if self.signs.is_empty() {
            return None;
        }
        let me = key(channel, &member.from);
        let by_key = |key: &str| self.signs.get(key).cloned().unwrap_or_default();
        let signs = by_key(&me).join(&by_key(&member.from));
        let gone = channel.refused.get(&member.from).is_some_and(|refusal| session_refused(&refusal.why));
        if signs.at_work(now_ms) && !gone {
            return None;
        }
        let lead = signs.closed.and_then(|(_, topic)| {
            let (holder, until) = self.leads.get(&topic)?;
            (*holder != me && now_ms < *until).then(|| (format!("{COORDINATOR}@{topic}"), holder.clone()))
        });
        let (lead, lead_is) = lead.unzip();
        Some(Finished { lead, lead_is })
    }
}

/// The coordinator of this topic, if it works now.
pub fn coordinator(channel: &Channel, now_ms: i64) -> Option<String> {
    let address = channel.addresses.get(COORDINATOR)?;
    address.holder.clone().filter(|_| standing(address, now_ms) == Standing::Live)
}

#[cfg(test)]
#[path = "attend_tests.rs"]
mod tests;
