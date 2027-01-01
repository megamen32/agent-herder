//! The ChatGPT profile holds at most [`LIMIT`] tabs. At capacity herder fails
//! open instead of refusing: it evicts its own oldest finished tab, else waits
//! for a lease to clear, else asks the owner. Everything here is a pure
//! function over the tab listing, herder's own records and the clock.
use super::{
    drafts::{Draft, DraftState},
    valid_route,
};
use serde_json::{Value, json};
use std::{cmp::Reverse, collections::{BTreeMap, HashSet}, time::Duration};

pub(super) const LIMIT: usize = 12;
/// How long a full profile is polled for a lease to clear before the owner is asked. With the page probes of
/// `tab_room` on top it must stay far below the owner's 60 s create deadline, or the answer is lost.
pub(super) const WAIT: Duration = Duration::from_secs(15);
pub(super) const POLL: Duration = Duration::from_millis(500);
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
    /// How long ago this process used the tab, when that was a moment ago (see `idle_tabs::mark_recent`).
    pub used_ago: Option<Duration>,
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

/// Tabs used a moment ago come after all others, the longest unused first. They are not banned: herder's own reads look at
/// every chat of a busy profile within two minutes, and a ban then refused every create (live 27.12, 20 tabs of 20).
/// A page that is answering or holds typed text is kept by the probe of `evict::one`, not by its age.
fn order(slot: &Slot) -> (Option<Reverse<Duration>>, u8, u64, u64) {
    (slot.used_ago.map(Reverse), rank(slot.used), slot.read_at, slot.id)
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
        .min_by_key(|slot| order(slot))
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

/// Whether a record of herder's names a tab it uses (its value is a tab id, not a time).
fn names_tab(drafts: &[Draft], key: &str) -> bool {
    match key.strip_prefix("draft:") {
        Some(_) => live_draft(drafts, key),
        // A tab herder opened only to read a chat is recorded as `readtab:<id>`; it carries no label when the
        // runner restarted, and must still count as herder's own so that it can be closed to make room.
        None => key.starts_with("conversation/") || key.starts_with("readtab:") || key.starts_with("idle:"),
    }
}

fn tracks(memory: &BTreeMap<String, u64>, drafts: &[Draft], tab: u64) -> bool {
    memory.iter().any(|(key, id)| *id == tab && names_tab(drafts, key))
}

/// The tab of a draft herder may still send: it stays whatever its page shows.
fn holds_live_draft(memory: &BTreeMap<String, u64>, drafts: &[Draft], tab: u64) -> bool {
    memory.iter().any(|(key, id)| *id == tab && key.starts_with("draft:") && live_draft(drafts, key))
}

/// Pure. Every tab herder's own records name (the anchor, chats, read tabs, live drafts): ours even without a route label.
pub(super) fn recorded(memory: &BTreeMap<String, u64>, drafts: &[Draft]) -> HashSet<u64> {
    memory.iter().filter(|(key, _)| key.as_str() == "anchor" || names_tab(drafts, key)).map(|(_, id)| *id).collect()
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
                used_ago: None,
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
            // The saved binding proves ownership of this particular tab, not another tab
            // a person has opened on the same conversation. It survives a lost route label.
            let target = format!("bezbrowser-tab-{id}");
            let bound_here = remote.is_some_and(|remote| drafts.iter().any(|d| {
                d.state == DraftState::Admitted && d.remote_id.as_deref() == Some(remote)
                    && d.target_id.as_deref() == Some(target.as_str())
            }));
            slot.herder |= clean && bound_here;
            if !clean {
                slot.herder = false;
            } else if memory.get("anchor") == Some(&id) {
                slot = Slot { used: Use::Anchor, herder: true, ..slot };
            } else if remote.is_some() {
                if slot.herder {
                    slot = match read {
                        Some(read_at) => Slot { used: Use::Read, read_at, ..slot },
                        None => Slot { used: Use::Unread, ..slot },
                    };
                }
            } else if slot.herder && slot.route.starts_with("/c/") && !holds_live_draft(memory, drafts, id) {
                // Herder's own chat at a route no chat id parses from (`/c/local-chatgpt:…`, live 29.12): it was kept as a
                // home or a reservation forever. It goes like a finished chat; the page probe keeps it while it answers or
                // holds text, and a live lease of anybody else's keeps it too.
                slot.used = Use::Read;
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
mod tests;
