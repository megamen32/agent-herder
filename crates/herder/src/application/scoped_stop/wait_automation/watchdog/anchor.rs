//! Which message of the chat a page read is bound to. A read counts only when it shows the
//! input the watchdog is watching; that input's message id comes from its stored receipt.
use super::*;
use serde_json::Value;

/// A continuation the watchdog sent may have no receipt: the adapter never reports one and its
/// outcome stays unknown. When the page then shows a message other than the one watched before,
/// that message is the continuation, or something newer: the chat has moved on, so the page's own
/// message is adopted as the one to bind to. A page still showing the old message is not adopted.
pub(super) fn adopted(
    own: Option<&str>,
    continuation: bool,
    previous: Option<&str>,
    page: Option<&str>,
) -> Option<String> {
    match (own, continuation, page) {
        (None, true, Some(page)) if previous != Some(page) => Some(page.to_owned()),
        _ => None,
    }
}

/// A continuation the watchdog settled as `rejected` may still have landed (the adapter reports no
/// receipt, so "unconfirmed" was all the reconcile could say). `latest_input` skips it and falls
/// back to an older input, and the page, which already shows the continuation, reads as
/// `input_mismatch` for the rest of the session. When such a continuation is newer than the
/// watched input and the page shows another message, the chat has moved on: bind to the page.
pub(super) fn past_rejected(own: &str, newer_rejected: bool, page: Option<&str>) -> String {
    match page {
        Some(page) if newer_rejected && page != own => page.to_owned(),
        _ => own.to_owned(),
    }
}

/// The message id the page must show for a read of the latest input to count.
pub(super) fn expected(
    writer: &Writer,
    w: &Watchdog,
    principal: &str,
    session: &str,
    input: &(String, String, String, Option<String>),
    watched: &str,
    address: &SessionAddress,
    observation: Option<&Value>,
) -> Option<String> {
    let id_of = |intent: &str, key: &str| match load_native_receipt(
        writer.connection(),
        &ReceiptBinding { intent_id: intent, principal, target_ref: session, request_key: key, address },
    ) {
        Ok(StoredReceipt::Found(r)) => w.control.input_message_id(&r.native_id),
        _ => None,
    };
    let own = id_of(&input.0, &input.1);
    if let Some(own) = &own {
        let newer = writer
            .connection()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM intents r WHERE r.target=?1 AND r.state='rejected'
                   AND r.request_key LIKE 'auto-continue:%'
                   AND r.rowid > (SELECT rowid FROM intents WHERE intent_id=?2))",
                rusqlite::params![session, input.0],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false);
        return Some(past_rejected(own, newer, observation.and_then(|v| v["input"].as_str())));
    }
    if !input.1.starts_with(super::auto_continue::KEY) {
        return own;
    }
    let previous = writer
        .connection()
        .query_row("SELECT request_key FROM intents WHERE intent_id=?1", [watched], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|key| id_of(watched, &key));
    adopted(None, true, previous.as_deref(), observation.and_then(|v| v["input"].as_str()))
}

#[test]
fn a_page_that_moved_past_the_watched_message_is_adopted_for_an_unproven_continuation() {
    for (own, continuation, previous, page, expected) in [
        // The receipt is there: nothing to adopt.
        (Some("m2"), true, Some("m1"), Some("m3"), None),
        // Not a continuation of ours: its own receipt or nothing.
        (None, false, Some("m1"), Some("m2"), None),
        // The page still shows the message watched before: the continuation has not shown up.
        (None, true, Some("m1"), Some("m1"), None),
        // No page message at all.
        (None, true, Some("m1"), None, None),
        // The chat moved on: adopt the page's message.
        (None, true, Some("m1"), Some("m2"), Some("m2")),
        // Nothing was watched before (no receipt then either): any message is new.
        (None, true, None, Some("m2"), Some("m2")),
    ] {
        assert_eq!(
            adopted(own, continuation, previous, page).as_deref(),
            expected,
            "{own:?} {continuation} {previous:?} {page:?}"
        );
    }
}

#[test]
fn a_settled_continuation_that_landed_does_not_blind_the_watchdog() {
    for (own, newer_rejected, page, expected) in [
        // Nothing newer was rejected: the receipt decides, as before.
        ("m1", false, Some("m2"), "m1"),
        // A rejected continuation is newer and the page moved on: bind to the page.
        ("m1", true, Some("m2"), "m2"),
        // The page still shows the watched message: the continuation has not shown up.
        ("m1", true, Some("m1"), "m1"),
        // No page message: keep the receipt.
        ("m1", true, None, "m1"),
    ] {
        assert_eq!(past_rejected(own, newer_rejected, page), expected, "{own} {newer_rejected} {page:?}");
    }
}
