use super::*;

fn of(what: Option<&str>, now: Option<&str>) -> Measure {
    Measure { what: what.map(Into::into), now: now.map(Into::into), ..Measure::default() }
}

#[test]
fn a_reading_changes_only_its_part_and_an_empty_text_clears_it() {
    let task = Task { measure: Some(of(Some("users"), Some("1"))), ..Task::default() };
    assert_eq!(next_measure(Some(&task), Some(of(None, Some("2")))), Some(of(Some("users"), Some("2"))));
    assert_eq!(next_measure(Some(&task), None), task.measure);
    assert_eq!(next_measure(Some(&task), Some(of(Some(""), Some(" ")))), None);
    assert!(of(Some(&"x".repeat(MAX_MEASURE_BYTES + 1)), None).check().is_err());
    assert!(of(Some("a\nb"), None).check().is_err());
}
