#[test]
fn only_final_read_answers_are_reusable() {
    let mut rows = json!([{"role":"assistant","id":"answer","_herder_index":{"phase":"final","completionStatus":"finished_successfully","endTurn":true}}]);
    assert_eq!(final_answer(&rows), Some("answer"));
    for (field, value) in [
        ("phase", json!("commentary")),
        ("endTurn", json!(false)),
        ("completionStatus", json!("in_progress")),
    ] {
        let mut partial = rows.clone();
        partial[0]["_herder_index"][field] = value;
        assert_eq!(final_answer(&partial), None);
    }
    rows.as_array_mut()
        .unwrap()
        .push(json!({"role":"user","id":"next"}));
    assert_eq!(final_answer(&rows), None);
}


/// Polls of the runner every 2 s while a turn runs must not claim the tab the turn keeps (every claim is a new lease):
/// the read of the mounted page answers `Unavailable` at once, with no call to the browser.
#[tokio::test]
async fn polls_during_a_held_turn_make_no_claim_of_its_tab() {
    use crate::adapters::cdp::CdpTargetIdentity;
    use std::sync::{Arc, Mutex};
    struct Counting(Mutex<Vec<String>>);
    impl crate::application::browser_chat_parent::BrowserMcp for Counting {
        fn call(&self, tool: &str, _: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
            self.0.lock().unwrap().push(tool.to_owned());
            // The page's script says the turn of the chat runs, since just now.
            let now = chrono::Utc::now().timestamp_millis();
            Ok(match tool {
                "browser_script_events" => json!({"events": [{"name": "conversation", "ts": now, "data": {"conversationId": "6b26ccc5-cc68-83ed-8328-7ccfd1d063c0", "startedAt": 10}}], "next": 1}),
                _ => Value::Null,
            })
        }
    }
    let chat = "6b26ccc5-cc68-83ed-8328-7ccfd1d063c0";
    let calls = Arc::new(Counting(Mutex::new(vec![])));
    let home = tempfile::tempdir().unwrap();
    let browser = "browser-hold-polls";
    let config = Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id: "node".into(), instance_id: "instance".into(), browser_context_id: "profile".into(), target_id: "bezbrowser-anchor".into() }, endpoint: "https://chatgpt.com".into(), scope: "a".repeat(64), origin_port: None, extension: None, browser_id: Some(browser.into()), bezbrowser_namespace: Some("binding".into()), bezbrowser_legacy_namespace: None, bezbrowser: Some(calls.clone()), home: home.path().into(), cwd: home.path().into() };
    super::super::page::hold_for_test(browser, 5, chat);
    for _ in 0..5 {
        assert_eq!(mounted_page(&config, chat).await.err(), Some(RpcError::Unavailable));
    }
    assert!(!calls.0.lock().unwrap().iter().any(|tool| tool != "browser_script_events"), "{:?}", calls.0.lock().unwrap());
    super::super::page::release_for_test(browser, 5);
}
