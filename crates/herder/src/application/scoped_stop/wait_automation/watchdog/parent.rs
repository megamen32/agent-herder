//! Whether a session has a parent to notify, which is what lets the watchdog continue it on its
//! own. The creator record names the parent, but it is written best-effort at create, and a
//! claude.ai parent also enrolls a callback of its own. A missing record with that enrollment is
//! a parent too: failing closed would leave the session unattended for the full stall interval.
pub(super) fn to_notify(from_record: Option<bool>, enrolled_cloud_parent: bool) -> Option<bool> {
    from_record.or(enrolled_cloud_parent.then_some(true))
}

#[test]
fn a_missing_creator_record_with_an_enrolled_parent_still_has_a_parent() {
    for (record, cloud, expected) in [
        (None, false, None),
        (None, true, Some(true)),
        (Some(false), true, Some(false)),
        (Some(true), false, Some(true)),
        (Some(false), false, Some(false)),
    ] {
        assert_eq!(to_notify(record, cloud), expected, "{record:?} {cloud}");
    }
}
