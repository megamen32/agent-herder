//! Why a call of the browser adapter was unavailable. `RpcError::Unavailable` is one variant for many causes; the place that
//! knows the cause names it (`note`), the frame of the failed call carries it as `data.error`, and the reader of the owner
//! (`ahap::read_failure`) shows it instead of a bare `remote_error`. The first cause named in a call wins (it is the root).
use std::{cell::Cell, future::Future};

tokio::task_local! { static CAUSE: Cell<Option<&'static str>>; }

/// The causes a call may name (a code that is not here is not shown by the reader of the owner).
pub(crate) const KNOWN: [&str; 11] = [
    "runner_busy_with_a_write", "browser_tabs_unreadable", "no_bezbrowser_binding", "tab_claim_failed", "tab_identity_failed",
    "draft_store_failed", "draft_limit", "reserve_marker_failed", "tab_create_queue_timeout", "chat_not_on_the_anchor", "anchor_open_paused",
];

/// Names the cause of the failure the current call is about to return.
pub(crate) fn note(cause: &'static str) {
    debug_assert!(KNOWN.contains(&cause), "{cause} is not a known cause");
    let _ = CAUSE.try_with(|slot| if slot.get().is_none() { slot.set(Some(cause)); });
}

/// The cause named so far in the current call (for the log line of a call that is about to return).
pub(crate) fn current() -> Option<&'static str> {
    CAUSE.try_with(Cell::get).ok().flatten()
}

/// Runs `work` as one call: its result with the cause it named (if any).
pub(super) async fn scoped<T>(work: impl Future<Output = T>) -> (T, Option<&'static str>) {
    CAUSE.scope(Cell::new(None), async {
        let result = work.await;
        (result, CAUSE.with(Cell::get))
    }).await
}

/// The cause named by a code of a frame, when it is one of ours.
pub(crate) fn known(code: &str) -> Option<&'static str> {
    KNOWN.iter().copied().find(|known| *known == code)
}

#[tokio::test]
async fn the_first_cause_named_in_a_call_is_the_one_that_comes_out() {
    let (value, cause) = scoped(async { note("draft_limit"); note("tab_claim_failed"); 7 }).await;
    assert_eq!((value, cause), (7, Some("draft_limit")));
    let (_, none) = scoped(async {}).await;
    assert_eq!(none, None);
    note("draft_limit"); // outside a call: nothing happens
}

#[test]
fn only_our_own_codes_are_shown() {
    assert_eq!(known("draft_limit"), Some("draft_limit"));
    assert_eq!(known("private text"), None);
}
