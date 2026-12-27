/// A tab that is created for a chat enters the chat itself: one load of the site, not the entry route and then the chat.
#[tokio::test]
async fn a_tab_created_for_a_chat_lands_on_the_chat_in_one_load() {
    let fake = Arc::new(FakeMcp::default());
    let landing = "https://chatgpt.com/c/6b2afb70-b850-83e8-b66f-5bb23c7e83fa".to_owned();
    let page = LANDING
        .scope(landing.clone(), PageConnection::claim_bezbrowser(fake.clone(), "browser".into(), identity(), None, "https://chatgpt.com", None, None))
        .await;
    assert!(page.is_ok());
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls[0].1["url"], "about:blank");
    let enters: Vec<String> = calls
        .iter()
        .filter_map(|(tool, args)| (tool == "browser_cdp").then(|| args["params"]["expression"].as_str()).flatten())
        .filter(|expression| expression.contains("location.assign"))
        .map(str::to_owned)
        .collect();
    assert_eq!(enters.len(), 1, "one navigation: {enters:?}");
    assert!(enters[0].contains(&landing) && !enters[0].contains("/chat\""), "{enters:?}");
}

/// A tab that was opened blank for the script and cannot enter the chat is closed, never left on `about:blank` to fill
/// the profile (the limit of tabs counts it).
#[tokio::test]
async fn a_tab_that_cannot_enter_the_chat_is_closed_not_left_blank() {
    let fake = Arc::new(FakeMcp::default());
    fake.drop_cdp.store(true, Ordering::Relaxed);
    let result = PageConnection::claim_bezbrowser(
        fake.clone(), "browser".into(), identity(), None, "https://chatgpt.com", None, None,
    )
    .await;
    assert!(result.is_err());
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls[0].1["url"], "about:blank");
    assert!(
        calls.iter().any(|(tool, args)| tool == "browser_tabs" && args["action"] == "close" && args["tabId"] == 41),
        "the blank tab is closed: {calls:?}"
    );
}

#[tokio::test]
async fn the_network_script_is_saved_for_our_tab_so_that_it_outlives_the_lease_and_read_by_cursor() {
    let fake = Arc::new(FakeMcp::default());
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(), "browser".into(), identity(), None, "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    assert!(page.install_network_script(true).await);
    let (events, next) = page.network_events(3).await.unwrap();
    assert_eq!((events.len(), next), (1, 7));
    page.remove_network_script().await;
    let calls = fake.calls.lock().unwrap();
    let save = calls.iter().find(|(tool, _)| tool == "browser_script_save").unwrap();
    assert_eq!(save.1["name"], "herder-chatgpt-network-41");
    assert_eq!((save.1["world"].as_str(), save.1["runAt"].as_str()), (Some("MAIN"), Some("document_start")));
    // Bound to the tab, not to the lease: a script bound to a lease stops (and its events are dropped) when the runner
    // releases the tab, and every turn after the first one is then unseen (live 23.12).
    // Exactly `{tabId}`: the tool refuses any other key in `scope` (the browser is the top-level `browserId`), and a
    // refused save left every new tab without its script (live 23.12, armed=false).
    assert_eq!(save.1["scope"], serde_json::json!({"tabId": 41}));
    assert_eq!(save.1["browserId"], "browser");
    assert!(save.1["code"].as_str().is_some_and(|code| code.contains("backend-api")));
    let read = calls.iter().find(|(tool, args)| tool == "browser_script_events" && args["since"] == 3).unwrap();
    assert_eq!((read.1["tabId"].as_u64(), read.1["since"].as_u64()), (Some(41), Some(3)));
    assert!(calls.iter().any(|(tool, args)| tool == "browser_script_delete" && args["name"] == "herder-chatgpt-network-41"));
}

#[tokio::test]
async fn a_tab_that_is_not_ours_gets_the_script_for_the_lease_and_the_tab_at_once() {
    let fake = Arc::new(FakeMcp::default());
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(), "browser".into(), identity(), None, "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    assert!(page.install_network_script(false).await);
    let calls = fake.calls.lock().unwrap();
    let saves: Vec<_> = calls.iter().filter(|(tool, _)| tool == "browser_script_save").collect();
    let last = saves.last().unwrap();
    // Bridge 0.8.6: both keys inject the script into the loaded page now and keep the scope of the tab after the lease ends.
    assert_eq!(last.1["scope"], serde_json::json!({"leaseId": "lease-1", "tabId": 41}));
}


#[tokio::test]
async fn the_sweep_deletes_the_script_of_a_closed_tab_from_the_bridges_wrapped_list() {
    let fake = Arc::new(FakeMcp::default());
    let mut page = PageConnection::claim_bezbrowser(fake.clone(), "sweep-browser".into(), identity(), None, "https://chatgpt.com", None, None).await.unwrap();
    page.sweep_network_scripts().await;
    let deleted: Vec<Value> = fake.calls.lock().unwrap().iter().filter(|(tool, _)| tool == "browser_script_delete").map(|(_, args)| args["name"].clone()).collect();
    assert_eq!(deleted, vec![json!("herder-chatgpt-network-99")]);
}

#[tokio::test]
async fn a_refused_tab_release_retries_only_the_same_lease_once() {
    for (case, errors, expected) in [
        ("retry", vec!["FIXTURE_TEMPORARY"], 2),
        ("double", vec!["FIXTURE_TEMPORARY","FIXTURE_TEMPORARY"], 2),
        ("gone-lease", vec!["LEASE_REQUIRED"], 1),
        ("gone-tab", vec!["TAB_NOT_FOUND"], 1),
        ("ok", vec![], 1),
    ] {
        let fake = Arc::new(FakeMcp { release_errors: Mutex::new(errors.into()), ..FakeMcp::default() });
        let page = PageConnection::claim_bezbrowser(fake.clone(), format!("release-{case}"), identity(), None, "https://chatgpt.com", None, None)
            .await.unwrap();
        page.close().await;
        let calls = fake.calls.lock().unwrap();
        let releases: Vec<_> = calls.iter().filter(|(tool,_)| tool=="browser_tab_release").map(|(_,args)| args).collect();
        assert_eq!(releases.len(),expected,"{case}");
        assert!(releases.iter().all(|args| *args == releases[0]), "retry must not claim or change the lease");
    }
}

#[tokio::test]
async fn a_new_user_prevents_the_second_release() {
    let fake = Arc::new(FakeMcp { release_errors: Mutex::new(vec!["FIXTURE_TEMPORARY"].into()), ..FakeMcp::default() });
    release_tab(fake.clone(), "release-new-user", 41, "lease-1", ||
        !fake.calls.lock().unwrap().iter().any(|(tool,_)| tool == "browser_tab_release")).await.unwrap();
    assert_eq!(fake.calls.lock().unwrap().iter().filter(|(tool,_)| tool == "browser_tab_release").count(),1);
}
