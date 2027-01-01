//! Letters that herder writes about shared items ("item X is for you",
//! "closed the item that you filed", "you follow X: it is stuck") come in
//! bursts: on 29.12 one author got seven in 45 minutes, each a wake. Such a
//! letter carries `about`, and waits for the others: the first starts a wait
//! (`mailbox_cold`, `mail.gather_minutes`), then one wake carries them all.
//! A question, a breakage written by an agent and an answer wake at once and
//! take them along. Nothing is stored for it: what waits follows from the
//! topic lines, so a restart loses nothing.

use super::super::hand_out_member;
use super::decide::PostDecision;
use super::goal::GoalState;
use super::model::{Channel, Entry, Post};
use super::parse::render_entry;
use super::tag::Tag;
use super::task::task_key;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The shared item a letter tells of.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct About {
    pub item: String,
    /// The letter says that the item is open: offered, or back again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
}

impl About {
    pub fn of(item: &str, open: bool) -> Self {
        Self { item: item.into(), open }
    }
}

/// A letter that waits for other news about items.
pub fn gathers(post: &Post) -> bool {
    post.about.is_some() && post.tag != Some(Tag::Question)
}

/// When the first of the gathered letters was written.
pub fn gathered_since(letters: &[&Post]) -> Option<i64> {
    let written = |post: &&&Post| chrono::DateTime::parse_from_rfc3339(post.at.as_deref()?).ok();
    let times = letters.iter().filter(|post| gathers(post)).filter_map(|post| written(&post));
    times.map(|at| at.timestamp_millis()).min()
}

/// The letters that go, in their order: of each item only its newest letter,
/// and none that says an item is open when it runs again. A hand-out offer
/// whose item already went on to another worker, and the note that says so,
/// are left out too: the owner, 31.12, read one together in a bundle.
pub fn carried<'a>(channel: &Channel, letters: Vec<&'a Post>) -> Vec<&'a Post> {
    let item = |post: &Post| post.about.as_ref().filter(|_| gathers(post)).map(|about| (task_key(&about.item), about.open));
    let newest: BTreeMap<String, u64> = letters.iter().filter_map(|post| Some((item(post)?.0, post.seq))).collect();
    let runs = |key: &str| channel.tasks.get(key).is_some_and(|task| task.goal.state == GoalState::Active);
    let withdrawn: Vec<(String, &Post)> = letters.iter().filter_map(|post| {
        let id = super::super::hand_out_member::went_on(post)?;
        Some((task_key(&id), *post))
    }).collect();
    let mut withdrawn_letters = BTreeSet::new();
    for offer in &letters {
        let Some(id) = super::super::hand_out_member::offered_item(offer) else { continue };
        let key = task_key(&id);
        let note = withdrawn.iter().find(|(note_key, note)| {
            note_key == &key && note.seq > offer.seq && note.to == offer.to && !offer.to.is_empty()
        });
        if runs(&key) || note.is_some() {
            withdrawn_letters.insert(offer.seq);
            if let Some((_, note)) = note {
                withdrawn_letters.insert(note.seq);
            }
        }
    }
    let late: Vec<_> = channel
        .posts
        .iter()
        .filter_map(|post| Some((task_key(&hand_out_member::went_on(post)?), post)))
        .collect();
    let mut stale_offers = BTreeSet::new();
    let mut paired_notes = BTreeSet::new();
    for post in &letters {
        let Some(id) = hand_out_member::offered_item(post) else { continue; };
        let key = task_key(&id);
        // A hand-out note is addressed to the worker whose offer went on.
        // Match this particular offer, not every offer of the same item.
        let note = late.iter().find(|(item, note)| {
            item == &key && note.seq > post.seq && !post.to.is_empty() && note.to == post.to
        });
        if runs(&key) || note.is_some() {
            stale_offers.insert(post.seq);
            if let Some((_, note)) = note {
                paired_notes.insert(note.seq);
            }
        }
    }
    letters
        .into_iter()
        .filter(|post| {
            if stale_offers.contains(&post.seq) || paired_notes.contains(&post.seq) {
                return false;
            }
            match item(post) {
                Some((key, open)) => newest.get(&key) == Some(&post.seq) && !(open && runs(&key)),
                None => true,
            }
        })
        .collect()
}

/// The line of a decided letter, marked as news about an item.
pub(super) fn marked(decision: PostDecision, about: About) -> Option<String> {
    let PostDecision::Append { mut post, .. } = decision else { return None };
    post.seq = 0;
    post.about = Some(about);
    Some(render_entry(&Entry::Post(post)))
}

#[cfg(test)]
#[path = "gather_tests.rs"]
mod tests;
