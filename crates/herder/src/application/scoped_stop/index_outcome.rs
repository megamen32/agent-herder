use crate::search::{index::IndexOutcome, messages::IndexUpdate};

pub(super) fn snapshot_outcome(observed: usize, update: &IndexUpdate) -> IndexOutcome {
    if observed > 0 && update.inserted + update.updated + update.unchanged == 0 {
        IndexOutcome::Skipped
    } else if update.changed() == 0 {
        IndexOutcome::Unchanged
    } else {
        IndexOutcome::Updated
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinguishes_dropped_unchanged_and_empty_complete_snapshots() {
        let partial = IndexUpdate { state_changed: true, ..Default::default() };
        assert_eq!(snapshot_outcome(1, &partial), IndexOutcome::Skipped);
        assert_eq!(snapshot_outcome(0, &partial), IndexOutcome::Updated);
        assert_eq!(snapshot_outcome(1, &IndexUpdate { unchanged: 1, ..Default::default() }), IndexOutcome::Unchanged);
    }
}
