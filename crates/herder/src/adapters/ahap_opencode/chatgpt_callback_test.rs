#[test]
fn only_explicit_chatgpt_capacity_refusal_proves_non_submission() {
    assert!(matches!(transport_failure(AhapError::ChatGptTabLimit(crate::adapters::ahap::tab_limit::REASON.into())),
        SubmitError::DefinitelyNotSent {reason} if reason.contains("tab limit")));
    for error in [AhapError::Remote, AhapError::OutcomeUnknown] {
        assert!(matches!(transport_failure(error), SubmitError::OutcomeUnknown {..}));
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn chatgpt_callback_reads_one_bound_history_without_native_last_turn() {
    use crate::application::scoped_stop::wait_automation::{NativeTurnReader, NativeTurnStatus};
    let (dir, adapter) = setup_with_policy("callback", "chatgpt", SendMode::Queue, "chat").unwrap();
    let target = SessionAddress {
        instance: adapter.instance.clone(),
        native_session_id: "chat".into(),
    };
    let history = json!({"messages":[
        {"sessionId":"chat","id":"user1","nativeMessageId":"user1","role":"user"},
        {"sessionId":"chat","id":"answer","nativeMessageId":"answer","role":"assistant","text":"done"}],
        "index_observations":[{"id":"user1","metadata":{}},
        {"id":"answer","metadata":{"completionStatus":"finished_successfully","endTurn":true,"phase":null}}]});
    fs::write(dir.0.join("history"), history.to_string()).unwrap();
    let turn = adapter.observed_turn(&target, "user1").unwrap().unwrap();
    assert_eq!(turn.turn_id, "user1");
    assert_eq!(turn.status, NativeTurnStatus::Completed);
    assert_eq!(turn.last_assistant.as_deref(), Some("done"));
    let trace = fs::read_to_string(dir.0.join("trace")).unwrap();
    assert_eq!(
        trace
            .lines()
            .filter(|m| m.starts_with("get"))
            .collect::<Vec<_>>(),
        ["getSessionMessages"]
    );
}
