//! Process-local invalidations, not a public event feed. Consumers must read
//! the run again through its normal access checks before displaying anything.
use super::runs::Index;
use std::sync::LazyLock;
use tokio::sync::broadcast;

static CHANGES: LazyLock<broadcast::Sender<String>> =
    LazyLock::new(|| broadcast::channel(128).0);

pub fn subscribe_workflow_changes() -> broadcast::Receiver<String> {
    CHANGES.subscribe()
}

pub(super) fn published(before: Option<&Index>, after: &Index) {
    if CHANGES.receiver_count() > 0 {
        for id in after.changed_ids(before) {
            let _ = CHANGES.send(id);
        }
    }
}
