//! Tabs herder keeps for reading do not stay open for good. A tab of ours that nobody used for `IDLE`, that holds no lease,
//! no running turn, no typed text and is not pinned, is closed (live 24.12: the profile sat at its tab ceiling in the
//! normal state, and the owner closed "a crazy number of tabs" by hand). The decision is pure; the close itself is
//! `sessions::completed::evict::one`, which looks at the page first and keeps whatever is not provably finished.
use super::tab_capacity::{Lease, Slot, Use};
use std::{collections::HashMap, sync::{Mutex, OnceLock}, time::{Duration, Instant}};

/// How long a tab of ours may stand unused.
pub(super) const IDLE: Duration = Duration::from_secs(5 * 60);
/// A tab of ours that was used (taken, or its lease released after a turn) less than this ago makes room
/// only when no other tab can (and is too young for the sweep): live 24.12 a chat created by the autopilot lost its tab 18 s after its turn ended and the next read
/// had nothing to read from.
pub(super) const RECENT: Duration = Duration::from_secs(2 * 60);
/// How often the sweep looks, at most.
pub(super) const EVERY: Duration = Duration::from_secs(60);
/// How many tabs one sweep closes (each close is a page probe under a lease).
pub(super) const PER_SWEEP: usize = 2;

type Used = HashMap<(String, u64), Instant>;

fn used() -> &'static Mutex<Used> {
    static USED: OnceLock<Mutex<Used>> = OnceLock::new();
    USED.get_or_init(Default::default)
}

fn started() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// The runner took or used this tab now. Herder's own look at a tab is no use of it: live 27.12 the round over old chats
/// read every open tab again within two minutes, so all 12 tabs of pro100 counted as just used, none was ever closed, and
/// no new chat could be created. The end of a turn (`page/hold.rs`) still counts, whoever asked for it.
pub(in crate::adapters::browser) fn touch(browser: &str, tab: u64) {
    // The process-wide clock would make every test that takes a tab protect it for the next ones.
    if cfg!(test) && !browser.starts_with("browser-idle-") { return; }
    if !super::sessions::read_gap::asker().uses_the_tab() { return; }
    let _ = started();
    if let Ok(mut map) = used().lock() {
        map.insert((browser.to_owned(), tab), Instant::now());
        // Tabs that are gone are forgotten by the sweep; the map stays small anyway.
        if map.len() > 512 { map.retain(|_, at| at.elapsed() < IDLE * 4); }
    }
}

/// A use of the tab `ago`, for the tests that need tabs used lately (`touch` does nothing in tests).
#[cfg(test)]
pub(super) fn used_before(browser: &str, tab: u64, ago: Duration) {
    if let Some(at) = Instant::now().checked_sub(ago) {
        used().lock().unwrap().insert((browser.to_owned(), tab), at);
    }
}

/// What a tab this process never touched is counted older than the process: its real last use is unknown, and a runner that is
/// replaced every twenty minutes (live 25.12: rollouts at 04:55 and 05:17, 23 and 21 tabs open after 20 minutes) would otherwise
/// restart the idle clock of every tab of its predecessor and close none. The close itself looks at the page first and keeps
/// a running turn, typed text and a lease, so a guess that is too early costs a reopened tab, never a lost answer.
pub(super) const FORMER_PROCESS: Duration = Duration::from_secs(3 * 60);

/// Pure: for how long a tab went unused. A tab this process never touched (left by a former process) is as old as the
/// process plus [`FORMER_PROCESS`], so nothing is closed in the first two minutes of a run and the sweep reaches such tabs after.
pub(super) fn unused_for(last: Option<Instant>, process_start: Instant, now: Instant) -> Duration {
    match last {
        Some(at) => now.saturating_duration_since(at),
        None => now.saturating_duration_since(process_start) + FORMER_PROCESS,
    }
}

pub(super) fn idle_for(browser: &str, tab: u64) -> Duration {
    unused_for(last_used(browser, tab), started(), Instant::now())
}

/// The sweep looked at this tab and it had to stay (typed text, a running turn, not ours): the others get their turn first.
/// Live 30.12: the sweep began with the same two kept tabs every minute, 589 of the last 600 decisions, and reached no other.
pub(super) fn kept(browser: &str, tab: u64) {
    if let Ok(mut map) = looked().lock() {
        map.retain(|_, at| at.elapsed() < IDLE);
        map.insert((browser.to_owned(), tab), Instant::now());
    }
}

fn looked() -> &'static Mutex<Used> {
    static LOOKED: OnceLock<Mutex<Used>> = OnceLock::new();
    LOOKED.get_or_init(Default::default)
}

/// For how long the sweep has had no reason to pass the tab over: neither a use of it nor a look that kept it.
pub(super) fn due_for(browser: &str, tab: u64) -> Duration {
    let seen = looked().lock().ok().and_then(|map| map.get(&(browser.to_owned(), tab)).map(Instant::elapsed));
    seen.map_or(Duration::MAX, |ago| ago).min(idle_for(browser, tab))
}

fn last_used(browser: &str, tab: u64) -> Option<Instant> {
    used().lock().ok().and_then(|map| map.get(&(browser.to_owned(), tab)).copied())
}

/// How long ago this process last used the tab; `None` when it never did (a tab of a former process is no recent use).
pub(super) fn used_ago(browser: &str, tab: u64) -> Option<Duration> {
    last_used(browser, tab).map(|at| at.elapsed())
}

/// Pure: tabs of ours used lately carry how long ago that was, so that they make room last (`tab_capacity::eviction_plan`).
pub(super) fn mark_recent(slots: Vec<Slot>, used_ago: &dyn Fn(u64) -> Option<Duration>, recent: Duration) -> Vec<Slot> {
    slots
        .into_iter()
        .map(|slot| Slot { used_ago: used_ago(slot.id).filter(|ago| slot.herder && *ago < recent), ..slot })
        .collect()
}

/// Pure: the tabs to close now, oldest first, at most `max`. Only a tab herder owns (a label, its own lease records or a
/// read tab it remembers) and that is a conversation without a lease; anchors, reserved drafts, pinned chats, the owner's
/// own tabs and Dot rooms stay.
pub(super) fn pick(slots: &[Slot], unused: &dyn Fn(u64) -> Duration, idle: Duration, max: usize) -> Vec<u64> {
    let mut due: Vec<(Duration, u64)> = slots
        .iter()
        .filter(|slot| {
            slot.herder
                && matches!(slot.used, Use::Read | Use::Unread)
                && matches!(slot.lease, Lease::Free | Lease::Expired)
                && !slot.remote().is_some_and(|remote| crate::adapters::chatgpt::dots::is_session(&remote))
        })
        .map(|slot| (unused(slot.id), slot.id))
        .filter(|(age, _)| *age >= idle)
        .collect();
    due.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    due.into_iter().take(max).map(|(_, id)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOT: &str = "/dots/35ff2d12a14b7a36af7b888a77fa7c540775de6088f229e28fa98cd2db28cf17~6b194f3b506081929df3a21f625fe807";

    fn slot(id: u64, route: &str, used: Use, lease: Lease, herder: bool) -> Slot {
        Slot { id, title: String::new(), route: route.into(), used, lease, herder, read_at: 0, lease_id: None, used_ago: None }
    }
    fn chat(n: u64) -> String { format!("/c/c0010000-0000-4000-8000-{n:012}") }
    const MIN: Duration = Duration::from_secs(60);

    #[test]
    fn pro100_december_31_backlog_drains_without_closing_protected_tabs() {
        // Anonymized replay of the report: 11 released classifier chats (22–26 min),
        // three old work chats, plus controls for an anchor, a Dot, a live turn and a person's tab.
        let mut slots = vec![
            slot(1, "/", Use::Anchor, Lease::Free, true),
            slot(2, DOT, Use::Unread, Lease::Free, true),
            slot(3, &chat(3), Use::Unread, Lease::Live, true),
            slot(4, &chat(4), Use::Foreign, Lease::Free, false),
        ];
        slots.extend((10..24).map(|id| slot(id, &chat(id), Use::Unread, Lease::Free, true)));
        // At ten minutes, even a backlog that starts with a fresh idle clock has had
        // four full minute slots after becoming due (allow one minute of tick phase).
        for _ in 0..4 {
            let due = pick(&slots, &|id| if id < 21 { 22 * MIN } else { 8 * 60 * MIN }, IDLE, PER_SWEEP);
            slots.retain(|slot| !due.contains(&slot.id));
        }
        assert_eq!(slots.iter().map(|slot| slot.id).collect::<Vec<_>>(), [1, 2, 3, 4]);
    }

    #[test]
    fn ten_finished_chats_leave_only_the_anchor_after_the_idle_time_and_two_per_sweep() {
        let mut slots = vec![slot(1, "/", Use::Anchor, Lease::Free, true)];
        slots.extend((10..20).map(|id| slot(id, &chat(id), Use::Read, Lease::Free, true)));
        let old = |_: u64| 6 * MIN;
        let first = pick(&slots, &old, IDLE, PER_SWEEP);
        assert_eq!(first, vec![10, 11], "two per sweep, oldest id first among equals, never the anchor");
        let left: Vec<_> = slots.iter().filter(|s| !first.contains(&s.id)).cloned().collect();
        assert_eq!(pick(&left, &old, IDLE, 99).len(), 8);
        assert!(!pick(&slots, &old, IDLE, 99).contains(&1));
    }

    #[test]
    fn a_tab_used_a_moment_ago_makes_room_last_and_the_longest_unused_of_them_first() {
        use super::super::tab_capacity::{Plan, eviction_plan};
        let ago = |id: u64| match id { 30 => Some(Duration::from_secs(18)), 32 => Some(Duration::from_secs(90)), 31 => Some(10 * MIN), _ => None };
        let plan = |slots: Vec<Slot>| eviction_plan(&mark_recent(slots, &ago, RECENT), 0, 0, &std::collections::HashSet::new());
        let new = slot(30, &chat(30), Use::Read, Lease::Free, true); // its turn ended 18 s ago
        let old = slot(31, &chat(31), Use::Unread, Lease::Free, true); // used ten minutes ago
        let looked_at = slot(32, &chat(32), Use::Unread, Lease::Free, true); // used 90 s ago
        let former = slot(33, &chat(33), Use::Unread, Lease::Free, true); // never used by this process
        assert_eq!(plan(vec![new.clone(), looked_at.clone(), old]), Plan::Evict(31), "an older tab goes before the recent ones");
        assert_eq!(plan(vec![new.clone(), looked_at.clone(), former]), Plan::Evict(33), "a tab this process never used is no recent use");
        assert_eq!(plan(vec![new.clone(), looked_at]), Plan::Evict(32), "among recent tabs the longest unused goes, whatever its kind");
        assert_eq!(plan(vec![new.clone()]), Plan::Evict(30), "the profile is never refused because its tabs are recent");
        // What a caller pinned, and what somebody holds, stays whatever its age.
        for kept in [Slot { used: Use::Pinned, ..new.clone() }, Slot { lease: Lease::Live, ..new }] {
            assert_eq!(plan(vec![kept]), Plan::Ask);
        }
        let own = mark_recent(vec![slot(34, "/", Use::Foreign, Lease::Free, false)], &|_| Some(Duration::ZERO), RECENT);
        assert_eq!(own[0].used_ago, None, "the owner's own tab is not herder's use");
    }

    #[test]
    fn nothing_is_closed_before_the_idle_time_or_when_the_tab_is_not_ours_or_is_in_use() {
        let fresh = |_: u64| 4 * MIN;
        let old = |_: u64| 6 * MIN;
        let read = slot(10, &chat(10), Use::Read, Lease::Free, true);
        assert!(pick(&[read.clone()], &fresh, IDLE, 9).is_empty(), "used four minutes ago");
        assert_eq!(pick(&[read.clone()], &old, IDLE, 9), vec![10]);
        for kept in [
            slot(11, &chat(11), Use::Read, Lease::Live, true),        // held by someone: a running turn or a writer
            slot(12, &chat(12), Use::Read, Lease::Herder, true),      // the kept reading page of this process
            slot(13, &chat(13), Use::Read, Lease::Free, false),       // not provably ours (the owner's own tab)
            slot(14, &chat(14), Use::Foreign, Lease::Free, false),
            slot(15, &chat(15), Use::Pinned, Lease::Free, true),      // a chat a caller still needs
            slot(16, "/", Use::Reserved, Lease::Free, true),          // an unsent draft
            slot(17, "/", Use::Home, Lease::Free, true),
            slot(18, DOT, Use::Unread, Lease::Free, true),            // the Dot room
        ] {
            assert!(pick(&[kept.clone()], &old, IDLE, 9).is_empty(), "{:?}", kept);
        }
    }

    #[test]
    fn a_chat_with_a_turn_not_yet_read_goes_on_the_same_idle_rule_and_a_tab_of_a_former_process_counts_from_the_process_start() {
        let unread = slot(20, &chat(20), Use::Unread, Lease::Expired, true);
        assert_eq!(pick(&[unread], &|_| 6 * MIN, IDLE, 9), vec![20], "the page probe of the close keeps a running turn");
        let start = Instant::now();
        let now = start + 2 * MIN;
        assert_eq!(unused_for(None, start, now), 5 * MIN, "unknown tab: as old as the process and the former one's last minutes");
        assert!(unused_for(None, start, start + MIN) < IDLE, "nothing of a former process is closed in the first two minutes");
        assert!(unused_for(None, start, start + 2 * MIN) >= IDLE, "and the sweep reaches it after");
        assert_eq!(unused_for(Some(start + MIN), start, now), MIN);
    }
}
