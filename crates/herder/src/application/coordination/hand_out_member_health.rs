//! Member health follows offer receipts, not an item's eventual outcome.
//! Each receipt replies to its original offer in the durable mailbox.
use super::channel::{Channel, Tag, address::COORDINATOR, parse_due};
use super::hand_out::{Letter, is_hands};
use std::collections::{BTreeMap, BTreeSet};

const MISSES: usize = 3;
const REPORTER: &str = "herder-hands-member-health";

#[derive(Default)]
pub(super) struct Health<'a> {
    misses: usize,
    /// The receipt that crossed the threshold, stable until the next take.
    threshold: Option<(&'a str, u64)>,
}

impl Health<'_> {
    pub(super) fn limited(&self) -> bool {
        self.threshold.is_some()
    }
}

pub(super) fn history(channels: &[(String, Channel)]) -> BTreeMap<&str, Health<'_>> {
    let mut receipts = Vec::new();
    for (topic, channel) in channels {
        for post in &channel.posts {
            if post.tag != Some(Tag::Log) || !is_hands(&post.from) {
                continue;
            }
            let Some((seq, (kind, _))) = post.reply_to.zip(
                post.nonce.as_deref().and_then(|nonce| nonce.rsplit_once('-')),
            ) else { continue };
            let missed = match kind {
                "dot-miss" => true,
                "dot-taken" => false,
                _ => continue,
            };
            let Some(at) = post.at.as_deref().and_then(parse_due) else { continue };
            // Deleting a post leaves a gap; the remaining posts stay in sequence order.
            let Ok(index) = channel.posts.binary_search_by_key(&seq, |offer| offer.seq) else {
                continue;
            };
            let offer = &channel.posts[index];
            if seq >= post.seq || offer.from != post.from || offer.tag != Some(Tag::Important) {
                continue;
            }
            let [member] = offer.to.as_slice() else { continue };
            receipts.push((at, topic.as_str(), post.seq, seq, member.as_str(), missed));
        }
    }

    receipts.sort_unstable();
    let mut offers = BTreeSet::new();
    let mut health: BTreeMap<&str, Health<'_>> = BTreeMap::new();
    for (_, topic, receipt, offer, member, missed) in receipts {
        if !offers.insert((topic, offer)) {
            continue;
        }
        let current = health.entry(member).or_default();
        if missed {
            current.misses += 1;
            if current.misses == MISSES {
                current.threshold = Some((topic, receipt));
            }
        } else {
            *current = Health::default();
        }
    }
    health
}

pub(super) fn notices(members: &[String], channels: &[(String, Channel)]) -> Vec<Letter> {
    let health = history(channels);
    members.iter().filter_map(|member| {
        let (topic, receipt) = health.get(member.as_str())?.threshold?;
        let nonce = format!("dot-silent-{receipt}");
        if channels.iter().any(|(name, channel)| name == topic && channel.posts.iter().any(
            |post| post.from == REPORTER && post.nonce.as_deref() == Some(nonce.as_str())
        )) {
            return None;
        }
        Some(Letter {
            topic: topic.into(),
            me: REPORTER.into(),
            to: vec![COORDINATOR.into()],
            text: format!("{member} did not take {MISSES} items in a row. It will get at most one at a time until it takes one."),
            nonce,
        })
    }).collect()
}
