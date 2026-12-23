//! Who should be woken about new letters. Pure: the folded channel and the
//! clock in, the wakes to deliver out.

use super::decide::unread_for;
use super::model::{Channel, Post};

/// A member that was woken but has not opened the mailbox is woken again only
/// for a newer letter and not sooner than this.
pub const REWAKE_MS: i64 = 60 * 60 * 1000;

/// Delays after a failed delivery; then the wake is given up and recorded.
const RETRY_MS: [i64; 5] = [60_000, 300_000, 900_000, 1_800_000, 3_600_000];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wake {
    pub member: String,
    pub session: String,
    /// The newest letter this wake covers.
    pub up_to: u64,
    pub senders: Vec<String>,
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
            let read = channel.read.get(me).copied().unwrap_or(0);
            let (woken, woken_at) = channel.woken.get(me).copied().unwrap_or((0, 0));
            if woken > read && now_ms < woken_at.saturating_add(REWAKE_MS) {
                return None;
            }
            let letters: Vec<&Post> = unread_for(channel, me, now_ms)
                .into_iter()
                .filter(|post| post.seq > woken && calls_for(channel, post, me))
                .collect();
            let up_to = letters.last()?.seq;
            let mut senders: Vec<String> = Vec::new();
            for post in letters {
                if !senders.contains(&post.from) {
                    senders.push(post.from.clone());
                }
            }
            Some(Wake {
                member: me.into(),
                session: session.into(),
                up_to,
                senders,
            })
        })
        .collect()
}

/// When to try again after `failures` failed deliveries; `None` gives up.
pub fn retry_after(failures: usize) -> Option<i64> {
    RETRY_MS.get(failures.checked_sub(1)?).copied()
}

#[cfg(test)]
#[path = "wake_tests.rs"]
mod tests;
