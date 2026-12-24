//! One read of the first-send receipt, decided without I/O. The receipt op is read-only, so a
//! read that failed (the page has not navigated to the new chat yet, a history request raced the
//! send) is retried by the caller until its own deadline. Before, the first failed read ended
//! the wait as `Unknown`, and an unknown create leaves the draft unbound, the session unreadable
//! and the watchdog silent for as long as receipt recovery needs to give up (ten minutes).
use serde_json::Value;

/// How long the first-send receipt is waited for, and how many reads that allows. The chat's
/// address and its first message appear only once ChatGPT starts answering; on the maha account
/// (no model picker, a slow default model) that took 30 s and more, which ended the wait as
/// `Unknown`, left the draft unbound and the session unreadable. The reads are read-only.
pub(super) const WAIT_SECS: u64 = 150;
pub(super) const ATTEMPTS: u64 = 60;

/// The pause before read number `attempt` (0 is immediate): a ramp up to a steady poll.
pub(super) fn pause_ms(attempt: u64) -> u64 {
    if attempt == 0 { 0 } else { (200 * attempt).min(3_000) }
}

/// Pure: whether read number `attempt` makes no request of ours. The page's own events and what it holds carry the receipt (live
/// 24.12: a request of ours got a 429 and a cooldown, and the page's send had succeeded); only when neither has shown it for
/// a couple of seconds is a request of ours let through, one in four attempts (never again after a refusal of the provider),
/// instead of an answer of «unknown».
pub(super) fn offline_read(attempt: u64) -> bool {
    attempt < 4 || attempt % 4 != 0
}

#[test]
fn a_receipt_read_is_offline_first_and_a_request_of_ours_is_the_exception_after_the_first_seconds() {
    assert!((0..4).all(offline_read), "the first four reads (about 2 s) make no request");
    assert!(!offline_read(4) && offline_read(5) && offline_read(6) && offline_read(7) && !offline_read(8));
    assert!((0..ATTEMPTS).filter(|attempt| !offline_read(*attempt)).count() <= 15);
}

#[test]
fn the_receipt_wait_ramps_up_and_fits_its_deadline() {
    for (attempt, expected) in [(0, 0), (1, 200), (5, 1_000), (15, 3_000), (16, 3_000), (59, 3_000)] {
        assert_eq!(pause_ms(attempt), expected, "{attempt}");
    }
    let total: u64 = (0..ATTEMPTS).map(pause_ms).sum();
    // The deadline, not the attempt count, ends a wait that never settles.
    assert!(total > WAIT_SECS * 1_000 / 2 && total < WAIT_SECS * 1_000 * 2, "{total}");
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// Nothing decided yet: read again.
    Retry,
    /// The conversation id and the message id of the sent input.
    Done(String, String),
    /// The page answered something that cannot be a receipt.
    Unknown,
}

/// `read` is the page's answer to one receipt read, `None` when the read itself failed.
pub(super) fn step(read: Option<&Value>, observed: &mut Option<String>, before: &[String]) -> Step {
    let Some(value) = read else { return Step::Retry };
    match value.get("id") {
        Some(Value::String(id))
            if super::native_id(id) && observed.as_ref().is_none_or(|old| old == id) =>
        {
            *observed = Some(id.clone());
        }
        Some(Value::Null) if observed.is_none() => {}
        _ => return Step::Unknown,
    }
    match value.get("messageId") {
        Some(Value::String(id)) if super::native_id(id) && !before.contains(id) => {
            observed.clone().map_or(Step::Unknown, |route| Step::Done(route, id.clone()))
        }
        Some(Value::Null) => Step::Retry,
        _ => Step::Unknown,
    }
}

#[test]
fn a_failed_read_is_retried_and_only_a_malformed_answer_ends_the_wait() {
    use serde_json::json;
    let (route, message, old) = (
        "6b256d3b-1174-83ed-b31b-c0432ea0e6ac",
        "bfaab4e6-7b16-43e0-b066-41401be4d986",
        "1de5eb17-58cf-45e5-a22d-342856724f54",
    );
    let before = vec![old.to_string()];
    for (read, start, expected, observed_after) in [
        // The read failed: try again.
        (None, None, Step::Retry, None),
        // Not on the new chat yet.
        (Some(json!({"id": null, "messageId": null})), None, Step::Retry, None),
        // On the chat, message not there yet: remember the chat.
        (Some(json!({"id": route, "messageId": null})), None, Step::Retry, Some(route)),
        // The receipt.
        (Some(json!({"id": route, "messageId": message})), None, Step::Done(route.into(), message.into()), Some(route)),
        (Some(json!({"id": route, "messageId": message})), Some(route), Step::Done(route.into(), message.into()), Some(route)),
        // The chat changed under us.
        (Some(json!({"id": "6b256d3b-1174-83ed-b31b-c0432ea0e6ad", "messageId": null})), Some(route), Step::Unknown, Some(route)),
        // A message that was there before the click is not a receipt.
        (Some(json!({"id": route, "messageId": old})), None, Step::Unknown, Some(route)),
        // Not a receipt at all.
        (Some(json!({"id": 3})), None, Step::Unknown, None),
        (Some(json!({"id": route})), None, Step::Unknown, Some(route)),
    ] {
        let mut observed = start.map(str::to_owned);
        assert_eq!(step(read.as_ref(), &mut observed, &before), expected, "{read:?} {start:?}");
        assert_eq!(observed.as_deref(), observed_after, "{read:?} {start:?}");
    }
}
