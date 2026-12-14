use super::*;

#[test]
fn state_write_checks_revision_and_replays_receipt_without_clock() {
    let mut file = WorkflowFile::default();
    for (value, revision, writer, expected_ok, expected_changed) in [
        (1, Some(0), "first", true, true),
        (1, Some(0), "first", true, false),
        (2, Some(0), "other", false, false),
        (2, Some(1), "other", true, true),
    ] {
        let result = apply_state_write(&mut file, "sample", "key", json!(value), false, None, revision, Some("run"), writer, None, true, 123);
        assert_eq!(result.is_ok(), expected_ok);
        if let Ok((view, changed)) = result { assert_eq!(changed, expected_changed); assert_eq!(view.last_writer_at_ms, 123); }
    }
}
