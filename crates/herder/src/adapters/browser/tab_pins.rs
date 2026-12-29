//! Conversations a caller of herder still needs open. The profile holds a limited number of tabs and
//! evicts its own oldest finished one to make room; a caller that works through a conversation over
//! several reads (the autopilot) says which ones it holds, and those tabs are never closed for room.
//! The caller and the tab owner are different processes, so the set travels in one small file per
//! browser in the shared runtime directory, with a deadline: a caller that died stops pinning.
#[cfg(unix)]
use super::tab_capacity::{Slot, Use};
use std::collections::HashSet;

/// How long a published set holds without being published again.
pub const TTL_MS: u64 = 600_000;

/// Pure: the file text of a set that holds until `until_ms` (first line), one chat id per line.
pub fn render(chats: &[String], until_ms: u64) -> String {
    let mut text = format!("{until_ms}\n");
    for chat in chats.iter().filter(|chat| valid(chat)) {
        text.push_str(chat);
        text.push('\n');
    }
    text
}

/// Pure: the set a file text holds at `now_ms`. A text that is expired, empty or not ours holds nothing.
pub fn parse(text: &str, now_ms: u64) -> HashSet<String> {
    let mut lines = text.lines();
    let Some(until) = lines.next().and_then(|line| line.parse::<u64>().ok()) else { return HashSet::new() };
    if until <= now_ms {
        return HashSet::new();
    }
    lines.filter(|chat| valid(chat)).map(str::to_owned).collect()
}

fn valid(chat: &str) -> bool {
    !chat.is_empty() && chat.len() <= 64 && chat.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

/// Pure: the slots with every conversation of the pinned set marked `Pinned`. A tab that already has a
/// stronger claim (the anchor, a reserved draft) keeps it.
#[cfg(unix)]
pub(super) fn pin(slots: Vec<Slot>, pinned: &HashSet<String>) -> Vec<Slot> {
    if pinned.is_empty() {
        return slots;
    }
    slots
        .into_iter()
        .map(|slot| match slot.remote() {
            Some(remote) if pinned.contains(&remote) && !matches!(slot.used, Use::Anchor | Use::Reserved) => {
                Slot { used: Use::Pinned, herder: true, ..slot }
            }
            _ => slot,
        })
        .collect()
}

#[cfg(not(test))]
fn path(browser: &str) -> Option<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    let key: String = Sha256::digest(browser.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    Some(crate::adapters::chatgpt::shared_runtime_dir()?.join(format!(".herder-pins-{key}")))
}

/// Edge: publish the set the caller holds now (replaces the last one). Nothing to do without a runtime directory.
#[cfg(not(test))]
pub fn publish(browser: &str, chats: &[String], now_ms: u64) {
    let Some(path) = path(browser) else { return };
    let temp = path.with_extension("tmp");
    if std::fs::write(&temp, render(chats, now_ms + TTL_MS)).is_ok() {
        let _ = std::fs::rename(&temp, &path);
    }
}

#[cfg(test)]
pub fn publish(_: &str, _: &[String], _: u64) {}

/// Edge: the set published for this browser that still holds.
#[cfg(not(test))]
pub(super) fn current(browser: &str, now_ms: u64) -> HashSet<String> {
    path(browser).and_then(|path| std::fs::read_to_string(path).ok()).map(|text| parse(&text, now_ms)).unwrap_or_default()
}

#[cfg(test)]
pub(super) fn current(_: &str, _: u64) -> HashSet<String> {
    HashSet::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::adapters::browser::tab_capacity::{Lease, LIMIT, Plan, eviction_plan};

    const KEPT: &str = "6b2a522f-1cd8-83eb-bc00-7d01e3ee35f9";
    const OLD: &str = "6b2a4716-b778-83ed-88c8-f215ad6af4d0";

    #[cfg(unix)]
    fn slot(id: u64, remote: &str, used: Use, read_at: u64) -> Slot {
        Slot { id, title: String::new(), route: format!("/c/{remote}"), used, lease: Lease::Free, herder: true, read_at, lease_id: None, used_ago: None }
    }

    #[test]
    fn table_a_published_set_holds_until_its_deadline() {
        let text = render(&[KEPT.to_owned(), "bad id".to_owned(), OLD.to_owned()], 2_000);
        for (now, expected) in [(0, vec![KEPT, OLD]), (1_999, vec![KEPT, OLD]), (2_000, vec![]), (9_000, vec![])] {
            let got = parse(&text, now);
            assert_eq!(got, expected.into_iter().map(str::to_owned).collect::<HashSet<_>>(), "now={now}");
        }
        for junk in ["", "x\nabc", "\n", "not a number\n"] {
            assert!(parse(junk, 0).is_empty(), "{junk:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_full_profile_closes_the_other_conversation_not_the_pinned_one() {
        // The pinned tab is the oldest finished conversation: eviction would pick it first.
        let mut slots = vec![slot(1, KEPT, Use::Read, 1), slot(2, OLD, Use::Read, 5)];
        while slots.len() < LIMIT {
            slots.push(slot(900 + slots.len() as u64, "other", Use::Foreign, 0));
            slots.last_mut().unwrap().lease = Lease::Live;
        }
        let none = HashSet::new();
        assert_eq!(eviction_plan(&slots, 0, 0, &none), Plan::Evict(1));
        let pinned = pin(slots.clone(), &HashSet::from([KEPT.to_owned()]));
        assert_eq!(pinned[0].used, Use::Pinned);
        assert_eq!(eviction_plan(&pinned, 0, 0, &none), Plan::Evict(2));
    }

    #[cfg(unix)]
    #[test]
    fn when_only_pinned_tabs_could_go_the_owner_is_asked_not_a_pinned_tab_closed() {
        let mut slots = vec![slot(1, KEPT, Use::Read, 1)];
        while slots.len() < LIMIT {
            slots.push(slot(900 + slots.len() as u64, "other", Use::Foreign, 0));
            slots.last_mut().unwrap().lease = Lease::Live;
        }
        let pinned = pin(slots, &HashSet::from([KEPT.to_owned()]));
        assert_eq!(eviction_plan(&pinned, 0, 0, &HashSet::new()), Plan::Ask);
    }

    #[cfg(unix)]
    #[test]
    fn a_stronger_claim_is_kept_and_an_empty_set_changes_nothing() {
        let slots = vec![slot(1, KEPT, Use::Reserved, 0), slot(2, OLD, Use::Home, 0)];
        assert_eq!(pin(slots.clone(), &HashSet::from([KEPT.to_owned()]))[0].used, Use::Reserved);
        assert_eq!(pin(slots.clone(), &HashSet::new()), slots);
    }
}
