use super::*;

#[test]
fn replay_outcome_prefers_errors_and_distinguishes_empty_from_pending() {
    let pending = vec![PendingCall { key:"key".into(), kind:"wait".into(), args:json!({}), issued_rev:0 }];
    for (result, calls, expected) in [
        (Err("error".to_owned()), pending.clone(), StepResult::Failed("error".into())),
        (Ok((Some("guest".into()), None)), pending.clone(), StepResult::Failed("guest".into())),
        (Ok((None, None)), vec![], StepResult::Completed(Value::Null)),
        (Ok((None, None)), pending.clone(), StepResult::Suspended(pending)),
    ] { assert_eq!(replay_result(result, calls), expected); }
}
