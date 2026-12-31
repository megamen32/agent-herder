//! Pure eligibility and edge-set policy for the durable wait graph.
use std::collections::BTreeSet;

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
}
