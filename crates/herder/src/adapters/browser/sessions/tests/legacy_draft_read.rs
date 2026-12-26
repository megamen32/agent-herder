use super::*;

#[tokio::test]
async fn owned_unconfirmed_legacy_draft_has_a_local_empty_history() {
    // All account checks and browser operations go to the existing inert
    // ActivityBrowser fixture, not a real browser or provider.
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(ActivityBrowser {
        calls: Mutex::new(vec![]),
        activities: Mutex::new(Default::default()),
        available: false,
        matched: false,
        parallel_calls: true,
        hint_tab: 1,
        next_tab: std::sync::atomic::AtomicU64::new(1),
        anchor_activity_error: false,
        release_gate: None,
        observe_gate: None,
    });
    let config = activity_config(home.path(), browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let key = sessions.drafts.create("local fixture").unwrap().id;
    let reference = format!("chatgpt::{key}");
    // Pending is a control for the existing verified-scope local empty read.
    assert_eq!(sessions.messages(&config, &reference, 10).await.unwrap(), json!([]));
    sessions.drafts.begin(&key).unwrap();
    sessions.drafts.uncertain(&key).unwrap();
    let before = sessions.drafts.get(&key).unwrap();
    assert_eq!(before.state, DraftState::Uncertain);
    assert!(before.remote_id.is_none());
    assert!(before.chatgpt_attempt.is_none());
    browser.calls.lock().unwrap().clear();

    let result = sessions.messages(&config, &reference, 10).await;
    let after = sessions.drafts.get(&key).unwrap();
    assert_eq!(after.state, DraftState::Uncertain);
    assert!(after.remote_id.is_none());
    assert!(after.chatgpt_attempt.is_none());
    // Existing account pin checks are allowed, but not a conversation
    // lookup, new tab, guessed route or mutation.
    for (tool, args) in browser.calls.lock().unwrap().iter() {
        assert_eq!(tool, "browser_cdp");
        assert_eq!(args["method"], "Runtime.evaluate");
        assert!(args["params"]["expression"].as_str().unwrap_or("").contains("chatGptAccount"));
    }
    assert_eq!(result.unwrap(), json!([]));
    sessions.close().await;
}
