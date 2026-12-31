//! An old observation remains visible even when it is no longer worth a wake.
use super::*;

pub(super) const EXPIRED: &str = "expired";
pub(super) const REASON: &str = "callback_expired_no_open_wait";
const MAX_AGE_MS: u64 = 86_400_000;
// Discovery can yield one row per child over several passes. Start the window
// at the earliest queued observation, not at each individual row.
const COLLECT_MS: u64 = 60_000;

pub(super) fn event_at(item: &OutboxItem) -> Option<u64> {
    item.payload["event_at_ms"].as_u64().filter(|at| *at != 0)
}

/// Admission is an upper bound on the event time, not evidence that the
/// event just happened. Untimed legacy rows with no admission evidence stay
/// on the ordinary path. Explicit sends are never subject to this policy.
pub(super) fn old(record: &Record, now: u64) -> bool {
    (record.item.payload["kind"].is_null()
        || record.item.payload["kind"] == "callback_delivery_failure")
        && event_at(&record.item)
            .or(record.created_at)
            .is_some_and(|at| now.saturating_sub(at) > MAX_AGE_MS)
}

pub(super) fn collection_elapsed(rows: &[&Record], now: u64) -> bool {
    let first = rows.iter().filter_map(|row| row.created_at).min();
    first.is_none_or(|created| now.saturating_sub(created) >= COLLECT_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_age_wins_over_recent_discovery_but_not_for_explicit_sends() {
        let now = 200_000_000;
        let mut row: Record = serde_json::from_value(json!({
            "item":{"child":"c","parent":"p","event_id":"turn","request_key":"key",
                "payload":{"event_at_ms":now - MAX_AGE_MS}},
            "created_at":now,"attempts":0,"ready_at":0,"finished":false,"receipt":null
        }))
        .unwrap();
        assert!(!old(&row, now));
        assert!(old(&row, now + 1));
        assert!(!collection_elapsed(&[&row], now + COLLECT_MS - 1));
        assert!(collection_elapsed(&[&row], now + COLLECT_MS));
        row.item.payload["kind"] = json!("explicit_cloud_delivery");
        assert!(!old(&row, now + MAX_AGE_MS + 1));
        row.item.payload = json!({});
        assert!(old(&row, now + MAX_AGE_MS + 1));
        row.created_at = None;
        assert!(!old(&row, now + MAX_AGE_MS + 1));
    }
}
