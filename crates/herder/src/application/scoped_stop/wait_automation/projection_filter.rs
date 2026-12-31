//! Pure eligibility and edge-set policy for the durable wait graph.
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn pending(phase: &str, wake_cancelled: bool, completed: bool) -> bool {
    phase == "armed" && !wake_cancelled && !completed
}

/// Returns false only when a new distinct pair was omitted at the bound.
/// A pair already visible as a delivery receipt is not a second map edge.
pub(super) fn insert_distinct(
    edges: &mut BTreeSet<(String, String)>,
    already_queued: &BTreeSet<(String, String)>,
    pair: (String, String),
    max: usize,
) -> bool {
    if already_queued.contains(&pair) || edges.contains(&pair) {
        return true;
    }
    if edges.len() >= max {
        return false;
    }
    edges.insert(pair);
    true
}

pub(super) type ExternalWaits = BTreeMap<(String, &'static str, String), Option<u64>>;

/// A timer is its admitted rule and a workflow is its admitted run, never a
/// synthetic session. Repeated waits for the same run create one edge.
pub(super) fn insert_external(
    waits: &mut ExternalWaits,
    waiter: String,
    kind: &'static str,
    target: String,
    due: Option<u64>,
    max: usize,
) -> bool {
    let key = (waiter, kind, target);
    if waits.contains_key(&key) {
        return waits.get(&key) == Some(&due);
    }
    if waits.len() >= max {
        return false;
    }
    waits.insert(key, due);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_armed_not_cancelled_and_uncompleted_is_pending() {
        assert!(pending("armed", false, false));
        assert!(!pending("armed", true, false));
        assert!(!pending("armed", false, true));
        for phase in [
            "paused",
            "cancelled",
            "dispatching",
            "waiting_receipt",
            "delivery_unknown",
            "confirmed",
            "rejected",
            "failed",
            "unknown",
        ] {
            assert!(!pending(phase, false, false));
        }
    }

    #[test]
    fn visible_queued_pair_duplicates_and_edge_limit_keep_one_graph_edge() {
        let first = ("parent".into(), "a".into());
        let second = ("parent".into(), "b".into());
        let third = ("parent".into(), "c".into());
        let queued = BTreeSet::from([first.clone()]);
        let mut edges = BTreeSet::new();
        assert!(insert_distinct(&mut edges, &queued, first, 1));
        assert!(edges.is_empty());
        assert!(insert_distinct(&mut edges, &queued, second.clone(), 1));
        assert!(insert_distinct(&mut edges, &queued, second.clone(), 1));
        assert!(!insert_distinct(&mut edges, &queued, third, 1));
        assert_eq!(edges, BTreeSet::from([second]));
    }
    #[test]
    fn external_records_keep_entity_kind_distinct_and_bound_duplicates() {
        let mut waits = ExternalWaits::new();
        assert!(insert_external(&mut waits, "owner".into(), "timer", "ref".into(), Some(9), 2));
        assert!(insert_external(&mut waits, "owner".into(), "workflow_run", "ref".into(), None, 2));
        assert!(insert_external(&mut waits, "owner".into(), "workflow_run", "ref".into(), None, 2));
        assert!(!insert_external(&mut waits, "owner".into(), "timer", "ref".into(), Some(10), 2));
        assert!(!insert_external(&mut waits, "other".into(), "timer", "ref".into(), Some(9), 2));
        assert_eq!(waits.len(), 2);
    }

}
