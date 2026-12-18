use super::{Error, QueueStatus, Snapshot, Value, number};

pub(super) fn blocked(allowed: bool, expected: u64, base: &Snapshot) -> Option<QueueStatus> {
    match (allowed, expected == base.revision) {
        (false, _) => Some(QueueStatus::NotSubmitted),
        (_, false) => Some(QueueStatus::StaleNoWrite),
        _ => None,
    }
}

pub(super) fn readback(
    ack: &Value,
    base: &Snapshot,
    fresh: &Snapshot,
) -> Result<QueueStatus, Error> {
    match ack["status"].as_str() {
        Some("stale") => Ok(QueueStatus::StaleNoWrite),
        Some("accepted" | "duplicate")
            if fresh.log_epoch == base.log_epoch
                && fresh.queue.auto_drain
                && fresh.revision >= base.revision
                && number(&ack["revisionAtDecision"]).is_ok_and(|r| r <= fresh.revision) =>
        {
            Ok(QueueStatus::Accepted)
        }
        _ => Err(Error::OutcomeUnknown),
    }
}

#[test]
fn exact_v4_revision_and_readback() {
    use QueueStatus::*;
    use serde_json::json;
    let snapshot = |revision, enabled| -> Snapshot {
        serde_json::from_value(json!({"sessionId":"owned","revision":revision,"seq":5,
            "logEpoch":"epoch","control":{"phase":"completedSuccess"},"queue":{"autoDrain":enabled,
            "items":[{"queueItemId":"oldest"},{"queueItemId":"newer"}]}}))
        .unwrap()
    };
    let base = snapshot(7, false);
    assert!(matches!(blocked(true, 6, &base), Some(StaleNoWrite)));
    assert!(!base.state().auto_drain);
    assert!(matches!(blocked(false, 7, &base), Some(NotSubmitted)));
    let fresh = snapshot(8, true);
    assert!(blocked(true, 8, &fresh).is_none());
    assert_eq!(
        fresh.state().oldest_queue_item_id.as_deref(),
        Some("oldest")
    );
    let ack = json!({"status":"accepted","revisionAtDecision":8});
    assert!(matches!(readback(&ack, &base, &fresh), Ok(Accepted)));
    assert!(readback(&ack, &base, &snapshot(8, false)).is_err());
    assert!(matches!(
        readback(&json!({"status":"stale"}), &base, &base),
        Ok(StaleNoWrite)
    ));
}
