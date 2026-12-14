use super::*;
use super::super::state_store::apply_write_plan;

#[test]
fn state_write_checks_revision_and_replays_receipt_without_clock() {
    let mut file = WorkflowFile::default();
    for (value, revision, writer, now, expected_ok, expected_changed) in [
        (1, Some(0), "first", 123, true, true),
        (1, Some(0), "first", 456, true, false),
        (2, Some(0), "other", 123, false, false),
        (2, Some(1), "other", 123, true, true),
    ] {
        let before = serde_json::to_value(&file).unwrap();
        let result = apply_state_write(&file, "sample", "key", json!(value), false, None, revision, Some("run"), writer, None, true, now);
        assert_eq!(serde_json::to_value(&file).unwrap(), before);
        assert_eq!(result.is_ok(), expected_ok);
        if let Ok(plan) = result { let (view, changed) = apply_write_plan(&mut file, plan); assert_eq!(changed, expected_changed); assert_eq!(view.last_writer_at_ms, 123); }
    }
}

#[test]
fn state_key_validation_uses_byte_limits() {
    for (workflow, key, valid) in [("".to_owned(), "key".to_owned(), false), ("workflow".to_owned(), "".to_owned(), false), ("w".repeat(128), "k".repeat(256), true), ("w".repeat(129), "key".to_owned(), false), ("workflow".to_owned(), "k".repeat(257), false)] {
        let result = validate_state_key(&workflow, &key);
        assert_eq!(result.is_ok(), valid);
        if let Err(error) = result { assert_eq!(error.kind(), io::ErrorKind::InvalidInput); }
    }
}
