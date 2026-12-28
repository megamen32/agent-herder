//! A delivery's inline answer waits a little for its receipt to become readable. The native receipt of a browser
//! chat is confirmed by reading the chat back, and that read sees the new message a few seconds after the send, so a
//! single reconcile right after the dispatch answered `outcome_unknown` for a message that had been delivered.
use std::future::Future;
use std::time::Duration;

/// Pure: the pauses between further reconcile attempts of a task's inline answer. A create is not retried here.
pub(super) fn pauses(is_create: bool) -> &'static [Duration] {
    const DELIVERY: [Duration; 4] = [Duration::from_secs(2), Duration::from_secs(3), Duration::from_secs(3), Duration::from_secs(4)];
    if is_create { &[] } else { &DELIVERY }
}

/// Run `attempt` (a reconcile that reports whether the task is settled) and repeat it after each pause until it is.
pub(super) async fn until_settled<F, Fut>(pauses: &[Duration], mut attempt: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    if attempt().await {
        return true;
    }
    for pause in pauses {
        tokio::time::sleep(*pause).await;
        if attempt().await {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn table_only_a_delivery_waits_for_its_receipt_and_not_for_long() {
        assert!(pauses(true).is_empty());
        let total: Duration = pauses(false).iter().sum();
        assert!(total >= Duration::from_secs(8) && total <= Duration::from_secs(15), "{total:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_receipt_that_shows_up_later_is_found_and_the_wait_stops_there() {
        for (settles_on, expected, calls) in [(1, true, 1), (3, true, 3), (5, true, 5), (6, false, 5)] {
            let seen = AtomicUsize::new(0);
            let settled = until_settled(pauses(false), || {
                let n = seen.fetch_add(1, Ordering::SeqCst) + 1;
                async move { n >= settles_on }
            })
            .await;
            assert_eq!((settled, seen.load(Ordering::SeqCst)), (expected, calls), "settles on {settles_on}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_create_is_reconciled_once() {
        let seen = AtomicUsize::new(0);
        let settled = until_settled(pauses(true), || { seen.fetch_add(1, Ordering::SeqCst); async { false } }).await;
        assert!(!settled);
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }
}
