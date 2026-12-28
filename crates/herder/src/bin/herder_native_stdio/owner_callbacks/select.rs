use super::*;

pub(super) fn reconcile_seen<K: Eq + std::hash::Hash>(seen: &mut HashMap<K, CallbackStamp>, current: &HashSet<K>) {
    seen.retain(|key, _| current.contains(key));
}

#[cfg(test)]
pub(super) fn select_candidates<K: Clone + Eq + std::hash::Hash>(
    rows: &[(K, bool, bool)],
    pending: &mut VecDeque<K>,
) -> HashSet<K> {
    select_candidates_with_budget(rows, pending, FULL_READ_BUDGET)
}

#[cfg(test)]
pub(super) fn select_candidates_with_budget<K: Clone + Eq + std::hash::Hash>(
    rows: &[(K, bool, bool)],
    pending: &mut VecDeque<K>,
    budget: usize,
) -> HashSet<K> {
    let eligible: HashSet<_> = rows
        .iter()
        .filter(|(_, changed, controlled)| *changed && *controlled)
        .map(|(key, _, _)| key.clone())
        .collect();
    pending.retain(|key| eligible.contains(key));
    let mut queued: HashSet<_> = pending.iter().cloned().collect();
    for (key, changed, controlled) in rows {
        if *changed && *controlled && queued.insert(key.clone()) {
            pending.push_back(key.clone());
        }
    }
    let mut selected = HashSet::new();
    for _ in 0..budget {
        let Some(key) = pending.pop_front() else {
            break;
        };
        selected.insert(key);
    }
    selected
}

#[cfg(test)]
pub(super) fn select_for_scan<K: Clone + Eq + std::hash::Hash>(
    rows: &[(K, bool, bool)],
    pending: &mut VecDeque<K>,
    kind: ScanKind<'_>,
) -> HashSet<K> {
    if matches!(kind, ScanKind::InputPolling) { return HashSet::new(); }
    if matches!(kind, ScanKind::Reactive(_)) {
        return rows
            .iter()
            .filter(|(_, changed, controlled)| *changed && *controlled)
            .map(|(key, _, _)| key.clone())
            .collect();
    }
    let budget = if matches!(kind, ScanKind::Full) {
        usize::MAX
    } else {
        FULL_READ_BUDGET
    };
    select_candidates_with_budget(rows, pending, budget)
}
