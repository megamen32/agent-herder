#[tokio::test]
async fn bezbrowser_claim_evaluate_and_list_are_identity_bound() {
    let fake = Arc::new(FakeMcp::default());
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    assert!(page.owns_target());
    assert_eq!(page.identity().target_id, "bezbrowser-tab-41");
    assert_eq!(
        page.location().await.unwrap()["origin"],
        "https://chatgpt.com"
    );
    assert_eq!(
        page.evaluate("location.origin").await.unwrap()["origin"],
        "https://chatgpt.com"
    );
    assert_eq!(page.list_targets().await.unwrap().len(), 1);
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls[0].0, "browser_tabs");
    assert_eq!(calls[0].1["active"], false);
    // A blank tab first: the network script is saved BEFORE the chat loads (one load, the script runs in it). The chat
    // is then entered through /chat (a plain `/` lands on /dots/home on some accounts).
    assert_eq!(calls[0].1["url"], "about:blank");
    let position = |wanted: &dyn Fn(&(String, Value)) -> bool| calls.iter().position(|call| wanted(call));
    let saved = position(&|(tool, _)| tool == "browser_script_save").expect("the script is saved");
    let entered = position(&|(tool, args)| tool == "browser_cdp" && args["params"]["expression"].as_str().is_some_and(|expression| expression.contains("location.assign") && expression.contains("https://chatgpt.com/chat"))).expect("the chat is entered");
    assert!(saved < entered, "the script is saved before the chat is entered: {saved} < {entered}");
    assert!(!calls.iter().any(|(_, args)| args["params"]["expression"].as_str().is_some_and(|expression| expression.contains("location.reload"))), "one load is enough: no reload");
    assert!(
        calls
            .iter()
            .filter(|(tool, _)| tool == "browser_cdp")
            .all(|(_, args)| args.get("sessionId").is_none())
    );
}

#[tokio::test]
async fn bezbrowser_uploads_inline_files_to_the_selected_remote_input() {
    let fake = Arc::new(FakeMcp::default());
    let bytes: Vec<u8> = (0..10 * 1024).map(|i| (i % 256) as u8).collect();
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    page.upload_files(
        "[data-herder-upload=\"ticket\"]",
        &[crate::domain::attachment::InlineAttachment {
            name: "proof-10k.txt".into(),
            mime_type: "text/plain".into(),
            data_base64: STANDARD.encode(&bytes),
        }],
    )
    .await
    .unwrap();
    let calls = fake.calls.lock().unwrap();
    let (_, args) = calls
        .iter()
        .find(|(tool, _)| tool == "browser_files_upload")
        .unwrap();
    assert_eq!(args["selector"], "[data-herder-upload=\"ticket\"]");
    assert_eq!(args["browserId"], "browser");
    assert_eq!(args["tabId"], 41);
    assert_eq!(args["leaseId"], "lease-1");
    assert_eq!(args["files"][0]["name"], "proof-10k.txt");
    assert_eq!(args["files"][0]["mimeType"], "text/plain");
    assert_eq!(
        STANDARD
            .decode(args["files"][0]["data"].as_str().unwrap())
            .unwrap(),
        bytes
    );
    assert_eq!(
        calls
            .iter()
            .filter(|(tool, _)| tool == "browser_files_upload")
            .count(),
        1
    );
}

#[tokio::test]
async fn bezbrowser_upload_outcome_unknown_is_not_repeated() {
    let fake = Arc::new(FakeMcp {
        drop_upload: true,
        ..Default::default()
    });
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    let result = page
        .upload_files(
            "[data-herder-upload=\"ticket\"]",
            &[crate::domain::attachment::InlineAttachment {
                name: "proof.txt".into(),
                mime_type: "text/plain".into(),
                data_base64: STANDARD.encode(b"proof"),
            }],
        )
        .await;
    assert!(matches!(result, Err(CdpError::OutcomeUnknown { .. })));
    assert_eq!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(tool, _)| tool == "browser_files_upload")
            .count(),
        1
    );
}

#[tokio::test]
async fn bezbrowser_upload_guard_blocks_text_when_submit_is_unknown() {
    let fake = Arc::new(FakeMcp {
        guard_unknown: true,
        ..Default::default()
    });
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    let result = page
        .site(
            "fill",
            json!({"cdpInput":true,"cdpUploadGuard":true,
        "id":null,"scope":"scope","ticket":"ticket","text":"must not be inserted"}),
            || "fill".into(),
        )
        .await;
    assert!(matches!(result, Err(CdpError::OutcomeUnknown { .. })));
    assert!(
        !fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(tool, args)| tool == "browser_cdp" && args["method"] == "Input.insertText")
    );
}

#[tokio::test]
async fn bezbrowser_fill_types_literal_text_and_falls_back_to_cdp_input() {
  for no_literal in [false, true] {
    let fake = Arc::new(FakeMcp { no_literal, ..FakeMcp::default() });
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();

    page.site(
        "fill",
        json!({"cdpInput": true, "text": "PONG", "ticket": "ticket-1"}),
        || "fill".into(),
    )
    .await
    .unwrap();

    let calls = fake.calls.lock().unwrap();
    let by_cdp = calls.iter().any(|(tool, args)| {
        tool == "browser_cdp"
            && args["method"] == "Input.insertText"
            && args["params"]["text"] == "PONG"
    });
    assert_eq!(by_cdp, no_literal);
    assert!(calls.iter().any(|(tool, args)| {
        tool == "browser_cdp"
            && args["method"] == "Runtime.evaluate"
            && args["params"]["expression"]
                .as_str()
                .is_some_and(|expression| expression.contains("__herderCdpInsertTextTicket"))
    }));
  }
}

#[tokio::test]
async fn bezbrowser_click_uses_the_provider_submit_control() {
    let fake = Arc::new(FakeMcp::default());
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();

    page.site("click", json!({"cdpClick": true}), || "click".into())
        .await
        .unwrap();

    let calls = fake.calls.lock().unwrap();
    assert!(calls.iter().any(|(tool, args)| {
        tool == "browser_cdp"
            && args["method"] == "Runtime.evaluate"
            && args["params"]["expression"] == "click"
    }));
    assert!(!calls.iter().any(|(tool, args)| {
        tool == "browser_cdp" && args["method"] == "Input.dispatchKeyEvent"
    }));
}

#[tokio::test]
async fn bezbrowser_click_does_not_dispatch_enter_when_composer_rejects() {
    let fake = Arc::new(FakeMcp {
        false_click: true,
        ..Default::default()
    });
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();

    page.site("click", json!({"cdpClick": true}), || "click".into())
        .await
        .unwrap();

    assert!(!fake.calls.lock().unwrap().iter().any(|(tool, args)| {
        tool == "browser_cdp" && args["method"] == "Input.dispatchKeyEvent"
    }));
}
