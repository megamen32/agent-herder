//! One read of the first-send receipt, decided without I/O. The receipt op is read-only, so a
//! read that failed (the page has not navigated to the new chat yet, a history request raced the
//! send) is retried by the caller until its own deadline. Before, the first failed read ended
//! the wait as `Unknown`, and an unknown create leaves the draft unbound, the session unreadable
//! and the watchdog silent for as long as receipt recovery needs to give up (ten minutes).
use serde_json::Value;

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
        Some(Value::String(id)
            if super::native_id(id) && observed.as_ref().is_none_or(|old| old == id)) =>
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
