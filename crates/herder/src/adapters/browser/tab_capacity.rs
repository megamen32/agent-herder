//! The ChatGPT profile holds at most [`LIMIT`] tabs. At capacity herder fails
//! open instead of refusing: it evicts its own oldest finished tab, else waits
//! for a lease to clear, else asks the owner. Everything here is a pure
//! function over the tab listing, herder's own records and the clock.
use super::{
    drafts::{Draft, DraftState},
    valid_route,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

pub(super) const LIMIT: usize = 12;
/// How long a full profile is polled for a lease to clear before the owner is asked. With the page probes of
/// `tab_room` on top it must stay far below the owner's 60 s create deadline, or the answer is lost.
pub(super) const WAIT: std::time::Duration = std::time::Duration::from_secs(15);
pub(super) const POLL: std::time::Duration = std::time::Duration::from_millis(500);
const HERDER_OWNER: &str = "herder-chatgpt";
const TITLE_CHARS: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lease {
    Free,
    /// The holder's five-minute lease ran out: the tab counts as unowned.
    Expired,
    /// Live, and held only by herder's own lease: herder may release it.
    Herder,
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Use {
    /// Herder's own reader connection.
    Anchor,
    /// Home tab holding a draft herder still tracks and may send.
    Reserved,
    /// Home tab no herder record points at.
    Home,
    /// Conversation whose final answer herder already read.
    Read,
    /// Conversation herder sent but never saw finish.
    Unread,
    /// Not provably herder's: the owner's own tab or one herder forgot.
    Foreign,
    /// A copy of a Dot that another tab shows too (see `tab_spare`).
    Spare,
    /// A conversation a caller of herder says it still needs open (see `tab_pins`): never closed to make room.
    Pinned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Slot {
    pub id: u64,
    pub title: String,
    /// `/` or `/c/<remote>`.
    pub route: String,
    pub used: Use,
    pub lease: Lease,
    pub herder: bool,
    /// When herder last read the final answer; zero when it never did.
    pub read_at: u64,
    /// The lease herder itself holds on the tab, when `lease` is `Herder`.
    pub lease_id: Option<String>,
}

impl Slot {
    /// The conversation or Dot the tab shows.
    pub(super) fn remote(&self) -> Option<String> {
        crate::adapters::chatgpt::dots::remote_of_path(&self.route).filter(|r| valid_route(r))
    }
}

/// Eviction order: empty homes, then finished conversations oldest read first,
/// then conversations a page probe must prove finished.
fn rank(used: Use) -> u8 {
    match used {
        Use::Home | Use::Spare => 0,
        Use::Read => 1,
        Use::Unread => 2,
        Use::Foreign => 3,
        Use::Anchor | Use::Reserved | Use::Pinned => 4,
    }
}

/// Anchors and reserved drafts never go. A live lease blocks a tab unless it is
/// herder's own on a finished conversation: that lease is released before the close.
fn evictable(slot: &Slot) -> bool {
    !matches!(slot.used, Use::Anchor | Use::Reserved | Use::Pinned)
        && match slot.lease {
            Lease::Free | Lease::Expired => true,
            Lease::Herder => slot.used == Use::Read && slot.lease_id.is_some(),
            Lease::Live => false,
        }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Plan {
    Evict(u64),
    Wait,
    Ask,
}

/// `waited_ms` is how long this call already polled and `budget_ms` its limit.
/// `excluded` lists tabs whose page probe vetoed the close: they are not probed again.
pub(super) fn eviction_plan(
    slots: &[Slot],
    waited_ms: u64,
    budget_ms: u64,
    excluded: &HashSet<u64>,
) -> Plan {
    let free = |slot: &Slot| !excluded.contains(&slot.id);
    match slots
        .iter()
        .filter(|slot| free(slot) && evictable(slot))
        .min_by_key(|slot| (rank(slot.used), slot.read_at, slot.id))
    {
        Some(slot) => Plan::Evict(slot.id),
        // A leased or answering herder tab frees itself, even when its probe just
        // vetoed a close; a manual tab never does.
        None
            if waited_ms < budget_ms
                && slots.iter().any(|slot| {
                    slot.used == Use::Unread || (slot.herder && matches!(slot.lease, Lease::Live | Lease::Herder))
                }) =>
        {
            Plan::Wait
        }
        None => Plan::Ask,
    }
}

/// The lease id of herder's own live lease on a tab, when every live lease there is herder's.
fn herder_lease_id(tab: &Value, held: &[&Value], now_ms: u64) -> Option<String> {
    let live: Vec<&&Value> = held
        .iter()
        .filter(|lease| lease["expiresAt"].as_u64().is_some_and(|at| at > now_ms))
        .collect();
    let owned = !live.is_empty()
        && live.iter().all(|lease| lease["owner"].as_str() == Some(HERDER_OWNER))
        && tab["owner"].as_str().is_none_or(|owner| owner == HERDER_OWNER);
    owned.then(|| live[0]["leaseId"].as_str().map(str::to_owned)).flatten()
}

/// A draft key keeps its blank home tab only while that draft can still be
/// sent. Admitted, uncertain or forgotten drafts leave the tab to the plain
/// home rank, so failed creates cannot fill the profile forever.
fn live_draft(drafts: &[Draft], key: &str) -> bool {
    drafts
        .iter()
        .any(|d| d.id == key && matches!(d.state, DraftState::Pending | DraftState::Sending))
}

fn tracks(memory: &BTreeMap<String, u64>, drafts: &[Draft], tab: u64) -> bool {
    memory.iter().any(|(key, id)| {
        *id == tab
            && match key.strip_prefix("draft:") {
                Some(_) => live_draft(drafts, key),
                // A tab herder opened only to read a chat is recorded as `readtab:<id>`; it carries no label when the
                // runner restarted, and must still count as herder's own so that it can be closed to make room.
                None => key.starts_with("conversation/") || key.starts_with("readtab:"),
            }
    })
}

/// Classify every ChatGPT tab of this profile.
pub(super) fn slots(
    listing: &Value,
    memory: &BTreeMap<String, u64>,
    drafts: &[Draft],
    browser: &str,
    now_ms: u64,
) -> Vec<Slot> {
    let empty = Vec::new();
    let tabs = listing["tabs"].as_array().unwrap_or(&empty);
    let leases = listing["leases"].as_array().unwrap_or(&empty);
    tabs.iter()
        .filter_map(|tab| {
            let id = tab["tabId"].as_u64().or_else(|| tab["id"].as_u64())?;
            if tab["browserId"].as_str().is_some_and(|own| own != browser) {
                return None;
            }
            let url = reqwest::Url::parse(tab["url"].as_str()?).ok()?;
            if url.host_str() != Some("chatgpt.com") {
                return None;
            }
            let clean = url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none();
            let held: Vec<&Value> =
                leases.iter().filter(|lease| lease["tabId"].as_u64() == Some(id)).collect();
            let live = tab["leased"].as_bool() == Some(true)
                || held.iter().any(|lease| lease["expiresAt"].as_u64().is_some_and(|at| at > now_ms));
            let own_lease = herder_lease_id(tab, &held, now_ms);
            let lease = match (live, held.is_empty(), own_lease.is_some()) {
                (true, _, true) => Lease::Herder,
                (true, _, false) => Lease::Live,
                (false, false, _) => Lease::Expired,
                (false, true, _) => Lease::Free,
            };
            let marked = tab["routeKey"].as_str().is_some_and(|key| key.starts_with("chatgpt:"))
                || tab["owner"].as_str() == Some(HERDER_OWNER)
                || held.iter().any(|lease| lease["owner"].as_str() == Some(HERDER_OWNER));
            let mut slot = Slot {
                id,
                title: tab["title"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(TITLE_CHARS)
                    .collect(),
                route: url.path().to_owned(),
                used: Use::Foreign,
                lease,
                herder: clean && (marked || tracks(memory, drafts, id)),
                read_at: 0,
                lease_id: own_lease,
            };
            let remote = slot.remote();
            let remote = remote.as_deref();
            let read = remote.and_then(|remote| {
                memory
                    .iter()
                    .find(|(key, _)| {
                        key.starts_with(&format!("idle:{remote}:"))
                            && key.rsplit_once(':').is_some_and(|(_, answer)| valid_route(answer))
                    })
                    .map(|(_, at)| *at)
            });
            let sent = remote.is_some_and(|remote| drafts.iter().any(|d| d.remote_id.as_deref() == Some(remote)));
            if !clean {
                slot.herder = false;
            } else if memory.get("anchor") == Some(&id) {
                slot = Slot { used: Use::Anchor, herder: true, ..slot };
            } else if remote.is_some() {
                slot = match (read, sent) {
                    (Some(read_at), _) => Slot { used: Use::Read, herder: true, read_at, ..slot },
                    (None, true) => Slot { used: Use::Unread, herder: true, ..slot },
                    (None, false) if slot.herder => Slot { used: Use::Unread, ..slot },
                    (None, false) => slot,
                };
            } else if tracks(memory, drafts, id) {
                slot = Slot { used: Use::Reserved, herder: true, ..slot };
            } else {
                slot.used = Use::Home;
            }
            Some(slot)
        })
        .collect()
}

fn state(slot: &Slot) -> &'static str {
    match (slot.used, slot.lease) {
        (Use::Anchor, _) => "anchor",
        (Use::Reserved, _) => "reserved",
        (Use::Pinned, _) => "pinned",
        (Use::Read, Lease::Live | Lease::Herder) => "leased",
        (Use::Read, _) => "read",
        (Use::Unread, Lease::Live | Lease::Herder) => "answering_leased",
        (Use::Unread, _) => "unread",
        (Use::Home, Lease::Live | Lease::Herder) => "home_leased",
        (Use::Home, _) => "home",
        (Use::Foreign | Use::Spare, Lease::Live | Lease::Herder) => "manual_leased",
        (Use::Foreign | Use::Spare, _) => "manual",
    }
}

/// Oldest first by what herder knows: never read, then least recently read.
/// An unsent draft counts as never read and loses least.
fn ask_rank(slot: &Slot) -> (u64, u8, u64) {
    let class = match slot.used {
        Use::Reserved => 0,
        Use::Read | Use::Home => 1,
        Use::Unread | Use::Foreign | Use::Spare | Use::Anchor | Use::Pinned => 2,
    };
    (slot.read_at, class, slot.id)
}

/// What the owner needs to decide: the oldest herder tab that blocked the
/// create, and every tab that is not evictable right now.
pub(super) fn ask_details(slots: &[Slot]) -> Value {
    let view = |slot: &Slot| {
        json!({"tab_id": slot.id, "title": slot.title, "route": slot.route, "state": state(slot)})
    };
    json!({
        "limit": LIMIT,
        "open": slots.len(),
        "waited_seconds": WAIT.as_secs(),
        "manual_tabs": slots.iter().filter(|slot| !slot.herder).count(),
        "oldest": slots
            .iter()
            .filter(|slot| !evictable(slot) && slot.herder && slot.used != Use::Anchor)
            .min_by_key(|slot| ask_rank(slot))
            .map(view),
        "blockers": slots.iter().filter(|slot| !evictable(slot)).take(crate::adapters::ahap::tab_limit::MAX_BLOCKERS).map(view).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::browser::drafts::DraftState;

    const B: &str = "profile";
    const REMOTE: &str = "c0010000-0000-4000-8000-000000000001";
    const OTHER: &str = "c0010000-0000-4000-8000-000000000002";
    const FORGOTTEN: &str = "c0010000-0000-4000-8000-000000000004";
    const NOW: u64 = 1_000_000;

    fn listing(tabs: Vec<Value>, leases: Vec<Value>) -> Value {
        json!({"browserId": B, "tabs": tabs, "leases": leases})
    }
    fn lease(id: u64, owner: &str, expires_at: u64) -> Value {
        json!({"tabId": id, "owner": owner, "expiresAt": expires_at, "ttlMs": 300_000, "leaseId": format!("lease-{id}")})
    }
    fn draft(id: &str, remote: Option<&str>) -> Draft {
        Draft {
            id: format!("draft:{id}"),
            title: String::new(),
            state: DraftState::Admitted,
            remote_id: remote.map(str::to_owned),
            target_id: None,
            first_message: None,
            zai_attempt: None,
            chatgpt_attempt: None,
        }
    }
    fn slot(id: u64, route: &str, used: Use, lease: Lease, herder: bool, read_at: u64) -> Slot {
        let lease_id = (lease == Lease::Herder).then(|| format!("lease-{id}"));
        Slot { id, title: format!("tab {id}"), route: route.into(), used, lease, herder, read_at, lease_id }
    }
    fn none() -> HashSet<u64> {
        HashSet::new()
    }
    /// Pad to the cap with the owner's leased tabs: they evict nothing and wait for nothing.
    fn full(slots: &[&Slot]) -> Vec<Slot> {
        let mut all: Vec<Slot> = slots.iter().map(|slot| (*slot).clone()).collect();
        while all.len() < LIMIT {
            all.push(slot(900 + all.len() as u64, "/c/mine", Use::Foreign, Lease::Live, false, 0));
        }
        all
    }

    #[test]
    fn table_listing_classifies_every_tab_from_herder_records() {
        let memory = BTreeMap::from([
            ("anchor".to_owned(), 1u64),
            ("draft:pending".to_owned(), 2u64),
            (format!("idle:{REMOTE}:answer"), 500u64),
            (format!("evicted:{FORGOTTEN}"), 9u64),
        ]);
        let drafts = [draft("sent", Some(OTHER))];
        let (path_read, path_other) = (format!("/c/{REMOTE}"), format!("/c/{OTHER}"));
        let listing = listing(
            vec![
                json!({"tabId": 1, "url": "https://chatgpt.com/"}),
                json!({"tabId": 2, "url": "https://chatgpt.com/?model=x", "title": "pending"}),
                json!({"tabId": 3, "url": format!("https://chatgpt.com/c/{REMOTE}"), "leased": true, "owner": "herder-chatgpt"}),
                json!({"tabId": 4, "url": format!("https://chatgpt.com/c/{OTHER}"), "routeKey": "chatgpt:binding"}),
                json!({"tabId": 5, "url": "https://chatgpt.com/"}),
                json!({"tabId": 6, "url": "https://chatgpt.com/c/manual"}),
                json!({"tabId": 7, "url": "https://chatgpt.com/c/forgotten"}),
                json!({"tabId": 8, "url": format!("https://chatgpt.com/c/{OTHER}"), "routeKey": "someone:else"}),
                json!({"tabId": 9, "url": "https://chatgpt.com/"}),
                json!({"tabId": 10, "url": "https://example.org/"}),
                json!({"tabId": 11, "url": "https://chatgpt.com/", "browserId": "other-browser"}),
            ],
            vec![lease(7, "herder-chatgpt", NOW - 1), lease(8, "someone", NOW + 1)],
        );
        let slots = slots(&listing, &memory, &drafts, B, NOW);
        let got: Vec<_> = slots
            .iter()
            .map(|s| (s.id, s.used, s.lease, s.herder, s.read_at, s.route.as_str(), s.title.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (1, Use::Anchor, Lease::Free, true, 0, "/", ""),
                (2, Use::Foreign, Lease::Free, false, 0, "/", "pending"),
                (3, Use::Read, Lease::Live, true, 500, path_read.as_str(), ""),
                (4, Use::Unread, Lease::Free, true, 0, path_other.as_str(), ""),
                (5, Use::Home, Lease::Free, false, 0, "/", ""),
                (6, Use::Foreign, Lease::Free, false, 0, "/c/manual", ""),
                (7, Use::Unread, Lease::Expired, true, 0, "/c/forgotten", ""),
                (8, Use::Unread, Lease::Live, true, 0, path_other.as_str(), ""),
                (9, Use::Home, Lease::Free, false, 0, "/", ""),
            ]
        );
    }

    #[test]
    fn a_read_tab_without_a_label_is_herders_own_and_closable() {
        let memory = BTreeMap::from([("readtab:7".to_owned(), 7u64)]);
        let listing = listing(vec![json!({"tabId": 7, "url": "https://chatgpt.com/c/forgotten"}), json!({"tabId": 8, "url": "https://chatgpt.com/c/mine"})], vec![]);
        let got = slots(&listing, &memory, &[], B, NOW);
        assert_eq!((got[0].used, got[0].herder), (Use::Unread, true), "recorded read tab");
        assert_eq!((got[1].used, got[1].herder), (Use::Foreign, false), "unrecorded tab stays the owner's");
        assert_eq!(eviction_plan(&got, 0, 1000, &HashSet::new()), Plan::Evict(7));
    }

    #[test]
    fn table_blank_home_tab_stays_reserved_only_for_a_draft_that_can_still_be_sent() {
        let with = |state: DraftState| {
            let mut d = draft("x", None);
            d.state = state;
            vec![d]
        };
        let memory = BTreeMap::from([("draft:x".to_owned(), 2u64)]);
        let listing = listing(vec![json!({"tabId": 2, "url": "https://chatgpt.com/"})], vec![]);
        for (drafts, expected) in [
            (with(DraftState::Pending), Use::Reserved),
            (with(DraftState::Sending), Use::Reserved),
            (with(DraftState::Admitted), Use::Home),
            (with(DraftState::Uncertain), Use::Home),
            (vec![], Use::Home),
        ] {
            let got = slots(&listing, &memory, &drafts, B, NOW);
            assert_eq!(got[0].used, expected, "{drafts:?}");
        }
    }

    #[test]
    fn table_listing_keeps_query_urls_foreign_and_titles_short() {
        let listing = listing(
            vec![
                json!({"tabId": 1, "url": format!("https://chatgpt.com/c/{REMOTE}?x=1"), "routeKey": "chatgpt:b", "leased": true}),
                json!({"tabId": 2, "url": "https://chatgpt.com/c/x", "title": format!("a\nb{}", "t".repeat(200))}),
            ],
            vec![],
        );
        let got = slots(&listing, &BTreeMap::new(), &[], B, NOW);
        assert_eq!((got[0].used, got[0].herder, got[0].lease), (Use::Foreign, false, Lease::Live));
        assert_eq!((got[1].title.chars().count(), got[1].title.contains('\n')), (TITLE_CHARS, false));
    }

    #[test]
    fn table_plan_evicts_homes_then_oldest_read_then_probed_conversations() {
        let anchor = slot(1, "/", Use::Anchor, Lease::Free, true, 0);
        let reserved = slot(2, "/", Use::Reserved, Lease::Free, true, 0);
        let read_new = slot(3, "/c/new", Use::Read, Lease::Free, true, 900);
        let read_old = slot(4, "/c/old", Use::Read, Lease::Free, true, 100);
        let unread = slot(5, "/c/unread", Use::Unread, Lease::Free, true, 0);
        let foreign = slot(6, "/c/manual", Use::Foreign, Lease::Free, false, 0);
        let home = slot(7, "/", Use::Home, Lease::Free, false, 0);
        for (tabs, skipped, expected) in [
            (vec![&anchor, &reserved, &read_new, &read_old], none(), Plan::Evict(4)),
            (vec![&anchor, &reserved, &read_new, &read_old, &home], none(), Plan::Evict(7)),
            (vec![&anchor, &reserved, &read_new], [4].into(), Plan::Evict(3)),
            (vec![&anchor, &reserved, &read_old, &unread], [4].into(), Plan::Evict(5)),
            (vec![&anchor, &reserved, &read_old, &unread, &foreign], [4, 5].into(), Plan::Evict(6)),
            (vec![&anchor, &reserved, &read_old], [4].into(), Plan::Ask),
            (vec![&anchor, &reserved], none(), Plan::Ask),
        ] {
            let tabs = full(&tabs);
            assert_eq!(eviction_plan(&tabs, 0, 0, &skipped), expected, "{tabs:?}");
        }
    }

    #[test]
    fn table_plan_expired_leases_do_not_block_and_live_ones_wait() {
        let tab = |lease| slot(3, "/c/read", Use::Read, lease, true, 10);
        for (lease, waited, budget, expected) in [
            (Lease::Free, 0, 0, Plan::Evict(3)),
            (Lease::Expired, 0, 0, Plan::Evict(3)),
            (Lease::Live, 0, 0, Plan::Ask),
            (Lease::Live, 0, 60_000, Plan::Wait),
            (Lease::Live, 59_999, 60_000, Plan::Wait),
            (Lease::Live, 60_000, 60_000, Plan::Ask),
        ] {
            assert_eq!(eviction_plan(&full(&[&tab(lease)]), waited, budget, &none()), expected, "{lease:?}");
        }
    }

    #[test]
    fn the_profile_holds_twelve_tabs() {
        // Live (22.12): at eight, a chat just created for the autopilot lost its tab before the autopilot's
        // one-chat-per-sweep read reached it.
        assert_eq!(LIMIT, 12);
    }

    #[test]
    fn a_freshly_created_unread_chat_is_closed_after_everything_else() {
        let anchor = slot(1, "/", Use::Anchor, Lease::Free, true, 0);
        let home = slot(7, "/", Use::Home, Lease::Free, false, 0);
        let read = slot(4, "/c/read", Use::Read, Lease::Free, true, 100);
        let old_unread = slot(5, "/c/old-unread", Use::Unread, Lease::Free, true, 0);
        let new_unread = slot(20, "/c/new-unread", Use::Unread, Lease::Free, true, 0);
        let mut left = vec![anchor, home, read, old_unread, new_unread];
        let mut order = Vec::new();
        loop {
            let tabs = full(&left.iter().collect::<Vec<_>>());
            match eviction_plan(&tabs, 0, 0, &none()) {
                Plan::Evict(id) => {
                    order.push(id);
                    left.retain(|slot| slot.id != id);
                }
                _ => break,
            }
        }
        assert_eq!(order, [7, 4, 5, 20], "empty home, read chat, oldest unread, the newest chat last");
    }

    #[test]
    fn table_plan_waits_only_for_what_frees_itself() {
        let unread = slot(3, "/c/unread", Use::Unread, Lease::Free, true, 0);
        let home_leased = slot(4, "/", Use::Home, Lease::Live, true, 0);
        let manual_leased = slot(5, "/c/manual", Use::Foreign, Lease::Live, false, 0);
        let reserved = slot(6, "/", Use::Reserved, Lease::Free, true, 0);
        let anchor = slot(7, "/", Use::Anchor, Lease::Free, true, 0);
        for (tabs, skipped, expected) in [
            (vec![&unread], none(), Plan::Evict(3)),
            (vec![&unread], [3].into(), Plan::Wait),
            (vec![&home_leased], none(), Plan::Wait),
            (vec![&manual_leased], none(), Plan::Ask),
            (vec![&reserved], none(), Plan::Ask),
            (vec![&anchor], none(), Plan::Ask),
        ] {
            let tabs = full(&tabs);
            assert_eq!(eviction_plan(&tabs, 1, 60_000, &skipped), expected, "{tabs:?}");
        }
    }

    #[test]
    fn table_herder_lease_is_ours_only_when_every_live_lease_is_herders_with_an_id() {
        let one_tab = |leases: Vec<Value>, mut tab: Value| {
            tab["url"] = json!(format!("https://chatgpt.com/c/{REMOTE}"));
            tab["tabId"] = json!(3);
            listing(vec![tab], leases)
        };
        let herder = json!({"tabId": 3, "owner": "herder-chatgpt", "expiresAt": NOW + 1, "leaseId": "mine"});
        let foreign = json!({"tabId": 3, "owner": "someone", "expiresAt": NOW + 1, "leaseId": "theirs"});
        let no_id = json!({"tabId": 3, "owner": "herder-chatgpt", "expiresAt": NOW + 1});
        let stale = json!({"tabId": 3, "owner": "herder-chatgpt", "expiresAt": NOW - 1, "leaseId": "old"});
        let leased = json!({"leased": true, "owner": "herder-chatgpt"});
        for (leases, tab, lease, lease_id) in [
            (vec![herder.clone()], leased.clone(), Lease::Herder, Some("mine")),
            (vec![herder.clone(), foreign.clone()], leased.clone(), Lease::Live, None),
            (vec![foreign.clone()], json!({"leased": true, "owner": "someone"}), Lease::Live, None),
            (vec![no_id.clone()], leased.clone(), Lease::Live, None),
            (vec![stale.clone()], json!({}), Lease::Expired, None),
            (vec![], leased.clone(), Lease::Live, None),
            (vec![herder.clone()], json!({"owner": "someone"}), Lease::Live, None),
            (vec![], json!({}), Lease::Free, None),
        ] {
            let got = slots(&one_tab(leases.clone(), tab.clone()), &BTreeMap::new(), &[], B, NOW);
            assert_eq!((got[0].lease, got[0].lease_id.as_deref()), (lease, lease_id), "{leases:?} {tab}");
        }
    }

    #[test]
    fn table_plan_closes_finished_herder_leases_and_never_active_or_manual_ones() {
        let finished = slot(3, "/c/read", Use::Read, Lease::Herder, true, 10);
        let answering = slot(4, "/c/unread", Use::Unread, Lease::Herder, true, 0);
        let manual = slot(5, "/c/manual", Use::Foreign, Lease::Herder, false, 0);
        let home = slot(6, "/", Use::Home, Lease::Herder, true, 0);
        let mut no_id = slot(7, "/c/read", Use::Read, Lease::Herder, true, 10);
        no_id.lease_id = None;
        for (tabs, skipped, budget, expected) in [
            (vec![&finished], none(), 0, Plan::Evict(3)),
            (vec![&finished, &answering], none(), 0, Plan::Evict(3)),
            (vec![&answering], none(), 0, Plan::Ask),
            (vec![&answering], none(), 60_000, Plan::Wait),
            (vec![&manual], none(), 60_000, Plan::Ask),
            (vec![&home], none(), 60_000, Plan::Wait),
            (vec![&no_id], none(), 0, Plan::Ask),
            (vec![&finished], [3].into(), 0, Plan::Ask),
        ] {
            let tabs = full(&tabs);
            assert_eq!(eviction_plan(&tabs, 1, budget, &skipped), expected, "{tabs:?}");
        }
    }

    #[test]
    fn table_ask_names_the_oldest_blocked_herder_tab_and_counts_manual_tabs() {
        let anchor = slot(1, "/", Use::Anchor, Lease::Live, true, 0);
        let reserved = slot(2, "/", Use::Reserved, Lease::Free, true, 0);
        let leased_new = slot(3, "/c/new", Use::Read, Lease::Live, true, 900);
        let leased_old = slot(4, "/c/old", Use::Read, Lease::Live, true, 100);
        let free = slot(5, "/c/free", Use::Read, Lease::Free, true, 5);
        let manual = slot(6, "/c/manual", Use::Foreign, Lease::Free, false, 0);
        let manual_leased = slot(7, "/c/mine", Use::Foreign, Lease::Live, false, 0);
        let tabs = vec![anchor, reserved, leased_new, leased_old, free, manual, manual_leased];
        let ask = ask_details(&tabs);
        assert_eq!(ask["oldest"], json!({"tab_id": 2, "title": "tab 2", "route": "/", "state": "reserved"}));
        assert_eq!((ask["manual_tabs"].as_u64(), ask["open"].as_u64(), ask["limit"].as_u64(), ask["waited_seconds"].as_u64()), (Some(2), Some(7), Some(LIMIT as u64), Some(WAIT.as_secs())));
        let blockers: Vec<_> = ask["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| (b["tab_id"].as_u64().unwrap(), b["state"].as_str().unwrap()))
            .collect();
        assert_eq!(blockers, vec![(1, "anchor"), (2, "reserved"), (3, "leased"), (4, "leased"), (7, "manual_leased")]);
        let without_draft: Vec<_> = tabs.iter().filter(|slot| slot.id != 2).cloned().collect();
        assert_eq!(ask_details(&without_draft)["oldest"]["tab_id"], 4);
        let only_manual: Vec<_> = tabs.iter().filter(|slot| !slot.herder).cloned().collect();
        assert!(ask_details(&only_manual)["oldest"].is_null());
    }

    /// Live 26.12.2026: the owner side knew only a limit of 8, no pinned tab and no Dot address, took the answer for an
    /// unknown outcome and forbade the retry, although no tab had been opened.
    #[test]
    fn the_owner_side_understands_what_a_full_profile_answers() {
        let dot = "/dots/35ff2d12a14b7a36af7b888a77fa7c540775de6088f229e28fa98cd2db28cf17~6b194f3b506081929df3a21f625fe807";
        let mut tabs = vec![
            slot(1, "/", Use::Anchor, Lease::Live, true, 0),
            slot(2, dot, Use::Pinned, Lease::Live, true, 0),
            slot(3, "/c/local-chatgpt%3A51b8edb0-c708-459f-b32a-fdedb9c34a92", Use::Home, Lease::Live, true, 0),
        ];
        tabs.extend((4..=20).map(|id| slot(id, dot, Use::Foreign, Lease::Live, false, 0)));
        for count in [3, 8, 20] {
            let details = ask_details(&tabs[..count]);
            let frame = json!({"jsonrpc": "2.0", "id": 1, "error": crate::adapters::ahap::tab_limit::ask(&details)});
            assert_eq!(crate::adapters::ahap::tab_limit::told(&frame), Some(details), "{count} tabs");
        }
    }
}
