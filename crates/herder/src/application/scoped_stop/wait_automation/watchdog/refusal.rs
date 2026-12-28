//! A continuation the adapter refused outright (`adapter_refused`, nothing was sent) is not a
//! reason to send the next one on the following check. ChatGPT refuses a send while an earlier
//! click of the tab is unconfirmed (`chatgpt_attempt_pending`, up to two minutes), and a
//! follow-up click never gets a receipt. Retrying every `POLL` only burns the continuation budget
//! in seconds: -21 sent three refused continuations in 20 s. The watchdog waits the refusal out.
use rusqlite::{Connection, OptionalExtension, params};

/// A little longer than the page's own window for an unconfirmed click (`UNCONFIRMED_MS`, 120 s).
pub(super) const HOLD_SECS: u64 = 130;

/// Whether the refusal recorded at `refused_at` still holds the next send back.
pub(super) fn hold(refused_at: Option<u64>, now: u64) -> bool {
    refused_at.is_some_and(|at| now.saturating_sub(at) < HOLD_SECS)
}

/// When the continuation `key` was refused by the adapter, if it was.
fn refused_at(c: &Connection, principal: &str, session: &str, key: &str) -> Option<u64> {
    c.query_row(
        "SELECT CAST(strftime('%s', t.updated_at) AS INTEGER) FROM intents i JOIN tasks t ON t.task_id=i.task_id
         WHERE i.principal=?1 AND i.target=?2 AND i.request_key=?3 AND i.state='rejected' AND t.result_json LIKE '%adapter_refused%'",
        params![principal, session, key],
        |r| r.get::<_, Option<i64>>(0),
    )
    .optional()
    .ok()
    .flatten()
    .flatten()
    .and_then(|secs| u64::try_from(secs).ok())
}

pub(super) fn held(c: &Connection, principal: &str, session: &str, key: &str, now: u64) -> bool {
    hold(refused_at(c, principal, session, key), now)
}

#[test]
fn a_refusal_holds_the_next_send_until_the_page_window_has_passed() {
    for (at, now, expected) in [
        (None, 1_000, false),
        (Some(1_000), 1_000, true),
        (Some(1_000), 1_000 + HOLD_SECS - 1, true),
        (Some(1_000), 1_000 + HOLD_SECS, false),
        // A clock that went back never holds for good.
        (Some(2_000), 1_000, true),
    ] {
        assert_eq!(hold(at, now), expected, "{at:?} {now}");
    }
}
