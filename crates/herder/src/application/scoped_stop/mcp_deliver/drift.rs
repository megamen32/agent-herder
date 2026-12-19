//! A stored delivery hash that differs from the one computed before the send is a conflict only
//! when it matches no mode the adapter may have negotiated. The hash covers the transport mode
//! (`current`, `queue`, `start`), and the adapter, not the caller, picks it: an idle ChatGPT session
//! advertises `queue` while the request said `start`. Reporting that as `idempotency_conflict`
//! (effect unknown, retry forbidden) hid the real outcome of a send that was merely refused.

/// `alternatives` are the hashes of the same payload under every mode.
pub(super) fn is_conflict(stored: &str, expected: &str, alternatives: &[String]) -> bool {
    stored != expected && !alternatives.iter().any(|candidate| candidate == stored)
}

#[test]
fn only_a_hash_no_mode_explains_is_a_conflict() {
    let alternatives = ["h-current".to_owned(), "h-queue".to_owned(), "h-start".to_owned()];
    for (stored, expected, conflict) in [
        ("h-start", "h-start", false),
        // Requested start, negotiated queue.
        ("h-queue", "h-start", false),
        ("h-current", "h-start", false),
        // Another payload under the same key.
        ("h-other", "h-start", true),
    ] {
        assert_eq!(is_conflict(stored, expected, &alternatives), conflict, "{stored} {expected}");
    }
    assert!(is_conflict("h-queue", "h-start", &[]));
}
