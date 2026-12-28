//! Which copies of a Dot's page may be closed to make room (pure).
use super::tab_capacity::{Lease, Slot, Use};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// Tabs that show a Dot and that no record of herder names: a blank tab turns into the Dot's page by itself, and herder
/// loses it. The room lives on the server, so of several such tabs only the newest one stays (it may be the owner's),
/// with the tab in front of its window.
pub(super) fn spare_dots(slots: Vec<Slot>, listing: &Value) -> Vec<Slot> {
    let front: HashSet<u64> = listing["tabs"].as_array().into_iter().flatten()
        .filter(|tab| tab["active"] == true).filter_map(|tab| tab["tabId"].as_u64().or_else(|| tab["id"].as_u64())).collect();
    let mut newest: BTreeMap<String, u64> = BTreeMap::new();
    let unknown_dot = |slot: &Slot| (slot.used == Use::Foreign && matches!(slot.lease, Lease::Free | Lease::Expired))
        .then(|| slot.remote()).flatten().filter(|remote| crate::adapters::chatgpt::dots::is_session(remote));
    for slot in &slots {
        if let Some(remote) = unknown_dot(slot) {
            let id = newest.entry(remote).or_insert(slot.id);
            *id = slot.id.max(*id);
        }
    }
    slots.into_iter().map(|slot| match unknown_dot(&slot) {
        Some(remote) if newest[&remote] != slot.id && !front.contains(&slot.id) => Slot { used: Use::Spare, ..slot },
        _ => slot,
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn slot(id: u64, route: &str, used: Use, lease: Lease, herder: bool) -> Slot {
        Slot { id, title: String::new(), route: route.into(), used, lease, herder, read_at: 0, lease_id: None, used_ago: None }
    }

    #[test]
    fn table_only_older_unowned_copies_of_one_dot_are_spare() {
        let (dot, other) = (format!("/dots/{}~{}", "a".repeat(64), "b".repeat(32)), format!("/dots/{}~{}", "c".repeat(64), "b".repeat(32)));
        let tabs = vec![
            slot(1, &dot, Use::Foreign, Lease::Free, false),
            slot(2, &dot, Use::Foreign, Lease::Expired, false),
            slot(3, &dot, Use::Foreign, Lease::Live, false),
            slot(4, &dot, Use::Foreign, Lease::Free, false), // in front of its window
            slot(5, &dot, Use::Foreign, Lease::Free, false), // the newest
            slot(6, &dot, Use::Unread, Lease::Free, true),
            slot(7, &other, Use::Foreign, Lease::Free, false),
            slot(8, "/c/manual", Use::Foreign, Lease::Free, false),
            slot(9, "/c/manual", Use::Foreign, Lease::Free, false),
        ];
        let got = spare_dots(tabs, &json!({"tabs": [{"tabId": 4, "active": true}, {"tabId": 1, "active": false}]}));
        let spare: Vec<u64> = got.iter().filter(|slot| slot.used == Use::Spare).map(|slot| slot.id).collect();
        assert_eq!(spare, [1, 2]);
    }
}
