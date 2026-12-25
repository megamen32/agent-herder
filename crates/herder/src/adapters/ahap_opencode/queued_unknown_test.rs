//! What the first decision lets through, the check right before the send must not refuse.

use super::tests::setup_with_policy;
use super::*;
use std::fs;

/// Live 25.12: letters to a ChatGPT chat and to a Dot were refused (`adapter_refused`, no reason) while the chat was
/// answering or its status could not be told: only the first of the two status reads knew that the queue may wait for it.
#[tokio::test]
async fn a_queued_send_reaches_a_chat_whose_activity_cannot_be_told() {
    for mode in ["chat_running", "chat_unknown"] {
        let (fixture, adapter) = setup_with_policy(mode, "chatgpt", SendMode::Queue, "chat").unwrap();
        let target = SessionAddress { instance: adapter.instance.clone(), native_session_id: "chat".into() };
        let snapshot = adapter.snapshot(&target).await.unwrap();
        assert_eq!(snapshot.activity, SessionActivity::Unknown, "{mode}");
        let (relaxed, snapshot) = crate::domain::adapter::relax_unknown(&snapshot, SendMode::Current);
        let plan = crate::domain::adapter::decide_send(&snapshot, &crate::domain::adapter::SendCommand { mode: relaxed }).unwrap();
        let sent = adapter.submit_bounded(plan.clone(), "hi", &RequestKey("key".into()));
        assert!(sent.is_ok(), "{mode}: {sent:?}");
        // A plan that needs an idle chat is still refused: nobody saw that it is idle.
        let start = DispatchPlan { mode: SendMode::Start, ..plan };
        let refused = adapter.submit_bounded(start, "hi", &RequestKey("key".into()));
        assert!(matches!(refused, Err(SubmitError::DefinitelyNotSent { .. })), "{mode}: {refused:?}");
        let sends = fs::read_to_string(fixture.0.join("trace")).unwrap().lines().filter(|m| *m == "sendMessage").count();
        assert_eq!(sends, 1, "{mode}");
    }
}
