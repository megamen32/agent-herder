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
    Slot { id, title: format!("tab {id}"), route: route.into(), used, lease, herder, read_at, lease_id, used_ago: None }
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
            (8, Use::Foreign, Lease::Live, false, 0, path_other.as_str(), ""),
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

/// Live 29.12: herder's own finished chats left at `/c/local-chatgpt:…` were never closed (no chat id parses from the route).
#[test]
fn table_herder_s_chat_without_a_chat_id_is_a_finished_chat_unless_a_live_draft_or_a_person_holds_it() {
    let own = "https://chatgpt.com/c/local-chatgpt:300";
    let sending = Draft { state: DraftState::Sending, ..draft("live", None) };
    for (tab, memory, used, herder, evictable_now) in [
        (json!({"tabId": 7, "url": own, "routeKey": "chatgpt:finished"}), vec![], Use::Read, true, true),
        (json!({"tabId": 7, "url": own}), vec![("conversation/x", 7)], Use::Read, true, true),
        (json!({"tabId": 7, "url": own}), vec![("readtab:7", 7)], Use::Read, true, true),
        (json!({"tabId": 7, "url": own}), vec![("draft:live", 7)], Use::Reserved, true, false),
        (json!({"tabId": 7, "url": own, "routeKey": "chatgpt:finished", "leased": true}), vec![], Use::Read, true, false),
        (json!({"tabId": 7, "url": own}), vec![], Use::Home, false, true),
        (json!({"tabId": 7, "url": "https://chatgpt.com/", "routeKey": "chatgpt:home"}), vec![], Use::Home, true, true),
    ] {
        let memory: BTreeMap<String, u64> = memory.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        let got = slots(&listing(vec![tab.clone()], vec![]), &memory, std::slice::from_ref(&sending), B, NOW);
        assert_eq!((got[0].used, got[0].herder), (used, herder), "{tab} {memory:?}");
        assert_eq!(evictable(&got[0]), evictable_now, "{tab} {memory:?}");
    }
}

#[test]
fn table_recorded_names_only_the_tabs_herder_s_records_use() {
    let sending = Draft { state: DraftState::Sending, ..draft("live", None) };
    let memory = BTreeMap::from([
        ("anchor".to_owned(), 1u64),
        ("conversation/x".to_owned(), 2),
        ("readtab:3".to_owned(), 3),
        ("draft:live".to_owned(), 4),
        ("draft:gone".to_owned(), 5),
        (format!("idle:{REMOTE}:answer"), 6),
        (format!("evicted:{REMOTE}"), 7),
    ]);
    assert_eq!(recorded(&memory, &[sending]), HashSet::from([1, 2, 3, 4, 6]));
}

#[test]
fn an_unlabelled_classifier_tab_is_owned_but_a_manual_copy_is_not() {
    let drafts = [Draft { target_id: Some("bezbrowser-tab-10".into()), ..draft("router", Some(REMOTE)) }];
    let listing = listing(
        [10, 11].map(|id| json!({"tabId":id, "url":format!("https://chatgpt.com/c/{REMOTE}")})).to_vec(),
        vec![],
    );
    let memory = BTreeMap::from([(format!("idle:{REMOTE}:answer"), 300)]);
    let tabs = slots(&listing, &memory, &drafts, B, NOW);
    assert_eq!(tabs.iter().map(|tab| (tab.used, tab.herder)).collect::<Vec<_>>(),
        [(Use::Read, true), (Use::Foreign, false)]);
}


#[test]
fn an_idle_answer_record_keeps_its_tab_herder_owned_after_lease_expires() {
    let memory = BTreeMap::from([(format!("idle:{REMOTE}:answer"), 7u64)]);
    let listing = listing(
        vec![
            json!({"tabId": 7, "url": format!("https://chatgpt.com/c/{REMOTE}")}),
            json!({"tabId": 8, "url": "https://chatgpt.com/c/manual"}),
        ],
        vec![lease(7, "herder-chatgpt", NOW - 1)],
    );
    let got = slots(&listing, &memory, &[], B, NOW);
    assert_eq!((got[0].used, got[0].herder), (Use::Read, true));
    assert_eq!(eviction_plan(&got, 0, 1000, &HashSet::new()), Plan::Evict(7));
}
