//! The ChatGPT profile holds at most [`LIMIT`] tabs. At capacity herder fails
//! open instead of refusing: it evicts its own oldest finished tab, else waits
//! for a lease to clear, else asks the owner. Everything here is a pure
//! function over the tab listing, herder's own records and the clock.
use super::{drafts::Draft, valid_route};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

pub(super) const LIMIT: usize = 8;
/// How long a full profile is polled for a lease to clear before the owner is asked.
pub(super) const WAIT: std::time::Duration = std::time::Duration::from_secs(60);
pub(super) const POLL: std::time::Duration = std::time::Duration::from_millis(500);
const HERDER_OWNER: &str = "herder-chatgpt";
const TITLE_CHARS: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lease {
    Free,
    /// The holder's five-minute lease ran out: the tab counts as unowned.
    Expired,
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
}

impl Slot {
    pub(super) fn remote(&self) -> Option<&str> {
        self.route.strip_prefix("/c/").filter(|r| valid_route(r))
    }
}

/// Eviction order: empty homes, then finished conversations oldest read first,
/// then conversations a page probe must prove finished.
fn rank(used: Use) -> u8 {
    match used {
        Use::Home => 0,
        Use::Read => 1,
        Use::Unread => 2,
        Use::Foreign => 3,
        Use::Anchor | Use::Reserved => 4,
    }
}

fn evictable(slot: &Slot) -> bool {
    slot.lease != Lease::Live && !matches!(slot.used, Use::Anchor | Use::Reserved)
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
                    slot.used == Use::Unread || (slot.herder && slot.lease == Lease::Live)
                }) =>
        {
            Plan::Wait
        }
        None => Plan::Ask,
    }
}

fn tracks(memory: &BTreeMap<String, u64>, tab: u64) -> bool {
    memory
        .iter()
        .filter(|(key, _)| key.starts_with("draft:") || key.starts_with("conversation/"))
        .any(|(_, id)| *id == tab)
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
            let lease = match (live, held.is_empty()) {
                (true, _) => Lease::Live,
                (false, false) => Lease::Expired,
                (false, true) => Lease::Free,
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
                herder: clean && (marked || tracks(memory, id)),
                read_at: 0,
            };
            let remote = slot.remote();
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
            } else if tracks(memory, id) {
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
        (Use::Read, Lease::Live) => "leased",
        (Use::Read, _) => "read",
        (Use::Unread, Lease::Live) => "answering_leased",
        (Use::Unread, _) => "unread",
        (Use::Home, Lease::Live) => "home_leased",
        (Use::Home, _) => "home",
        (Use::Foreign, Lease::Live) => "manual_leased",
        (Use::Foreign, _) => "manual",
    }
}

/// Oldest first by what herder knows: never read, then least recently read.
/// An unsent draft counts as never read and loses least.
fn ask_rank(slot: &Slot) -> (u64, u8, u64) {
    let class = match slot.used {
        Use::Reserved => 0,
        Use::Read | Use::Home => 1,
        Use::Unread | Use::Foreign | Use::Anchor => 2,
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
        "blockers": slots.iter().filter(|slot| !evictable(slot)).map(view).collect::<Vec<_>>(),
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
        json!({"tabId": id, "owner": owner, "expiresAt": expires_at, "ttlMs": 300_000})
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
        Slot { id, title: format!("tab {id}"), route: route.into(), used, lease, herder, read_at }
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
        assert_eq!((ask["manual_tabs"].as_u64(), ask["open"].as_u64(), ask["limit"].as_u64(), ask["waited_seconds"].as_u64()), (Some(2), Some(7), Some(8), Some(60)));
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
}
