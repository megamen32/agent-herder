#[tokio::test]
async fn lease_renews_before_a_near_expiry_command() {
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
    if let PageConnection::Bezbrowser { lease, .. } = &mut page {
        lease.expires_at = Instant::now();
    }
    page.href().await.unwrap();
    assert_eq!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(tool, _)| tool == "browser_tab_claim")
            .count(),
        1
    );
}

#[tokio::test]
async fn transport_drop_is_unknown_and_attached_tabs_are_never_closed() {
    let fake = Arc::new(FakeMcp {
        drop_cdp: AtomicBool::new(false),
        ..Default::default()
    });
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        Some("bezbrowser-tab-41"),
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    assert!(!page.owns_target());
    fake.drop_cdp.store(true, Ordering::Relaxed);
    assert!(matches!(
        page.site("send", Value::Null, || "drop".into()).await,
        Err(CdpError::OutcomeUnknown { .. })
    ));
    page.close_created_target().await;
    assert!(
        !fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(tool, args)| tool == "browser_tabs" && args["action"] == "close")
    );
}

#[tokio::test]
async fn lost_renewal_never_releases_or_closes_without_current_ownership() {
    let fake = Arc::new(FakeMcp {
        fail_claim: true,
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
    if let PageConnection::Bezbrowser { lease, .. } = &mut page {
        lease.expires_at = Instant::now();
    }
    assert!(page.close_checked().await.is_err(), "unknown renewal must not confirm release");
    assert!(
        !fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(tool, args)| { tool == "browser_tab_release" || args["action"] == "close" })
    );

    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    if let PageConnection::Bezbrowser { lease, .. } = &mut page {
        lease.expires_at = Instant::now();
    }
    page.close_created_target().await;
    assert!(
        !fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(tool, args)| { tool == "browser_tabs" && args["action"] == "close" })
    );
}

/// Since bezbrowser 0.8.4 a second claim by the same holder extends the same lease: parallel operations of the runner share
/// it, and the one that finishes first must not release what the other still uses.
#[tokio::test]
async fn a_shared_lease_is_released_only_by_the_last_operation_that_uses_it() {
    let fake = Arc::new(FakeMcp::default());
    let claim = || PageConnection::claim_bezbrowser(fake.clone(), "browser-shared".into(), identity(), Some("bezbrowser-tab-41"), "https://chatgpt.com", None, None);
    let (send, read) = (claim().await.unwrap(), claim().await.unwrap());
    let releases = || fake.calls.lock().unwrap().iter().filter(|(tool, _)| tool == "browser_tab_release").count();
    read.close_checked().await.unwrap();
    assert_eq!(releases(), 0, "the read finished first and released the lease the send still uses");
    send.close_checked().await.unwrap();
    assert_eq!(releases(), 1, "the last one releases");
}

/// The bridge rejects a command for a lease that was released or replaced: the command did not run, so the runner takes the
/// tab again and repeats it once (the integration stand caught commands with a released lease).
#[tokio::test]
async fn a_command_rejected_for_a_lost_lease_claims_the_tab_again_and_runs_once() {
    let fake = Arc::new(FakeMcp::default());
    let mut page = PageConnection::claim_bezbrowser(fake.clone(), "browser-lost-lease".into(), identity(), Some("bezbrowser-tab-42"), "https://chatgpt.com", None, None).await.unwrap();
    let before = fake.calls.lock().unwrap().iter().filter(|(tool, _)| tool == "browser_tab_claim").count();
    fake.lease_lost_once.store(true, Ordering::Relaxed);
    assert!(page.href().await.is_ok());
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|(tool, _)| tool == "browser_tab_claim").count(), before + 1, "claimed again once");
    let last = calls.iter().rev().find(|(tool, _)| tool == "browser_cdp").unwrap();
    assert_eq!(last.1["leaseId"], "lease-renewed", "the repeat carries the new lease");
}

/// The bridge hears a page script saved for a lease only while that lease holds the tab. The lease lost in the middle of a
/// connection is taken again, but the script stayed saved for the old one: every event of the next turn was lost.
#[tokio::test]
async fn the_page_script_of_a_lost_lease_is_saved_for_the_new_one_before_the_command_is_repeated() {
    for (tab, scope, saves) in [
        (43, json!({"tabId": 43, "leaseId": "over"}), 1),
        (44, json!({"tabId": 44}), 0),
        (45, json!({"tabId": 45, "leaseId": "lease-renewed"}), 0),
    ] {
        let fake = Arc::new(FakeMcp::default());
        let mut page = PageConnection::claim_bezbrowser(fake.clone(), "browser-lost-script".into(), identity(), Some(&format!("bezbrowser-tab-{tab}")), "https://chatgpt.com", None, None).await.unwrap();
        *fake.script_scope.lock().unwrap() = Some(scope.clone());
        let before = fake.calls.lock().unwrap().len();
        fake.lease_lost_once.store(true, Ordering::Relaxed);
        assert!(page.href().await.is_ok());
        let calls = fake.calls.lock().unwrap();
        let tools = calls[before..].iter().map(|(tool, _)| tool.as_str()).collect::<Vec<_>>();
        assert_eq!(tools.iter().filter(|tool| **tool == "browser_script_save").count(), saves, "{scope}: {tools:?}");
        assert_eq!(tools.last(), Some(&"browser_cdp"), "{scope}: the command runs after the script is heard: {tools:?}");
    }
}

/// Live 27.12.2026: the round over old chats claimed each open tab of pro100 every two minutes; each claim counted as a
/// use, so no tab was ever idle and the full profile refused every new chat.
#[cfg(unix)]
#[tokio::test]
async fn only_a_requested_read_makes_a_tab_recently_used() {
    use crate::adapters::browser::{idle_tabs::used_ago, sessions::read_gap::{Asker, asked_by}};
    for (asker, browser, used) in [(Asker::Background, "browser-idle-round", false), (Asker::Requested, "browser-idle-asked", true)] {
        let fake = Arc::new(FakeMcp::default());
        asked_by(asker, async {
            let page = PageConnection::claim_bezbrowser(fake.clone(), browser.into(), identity(), Some("bezbrowser-tab-7"), "https://chatgpt.com", None, None).await.unwrap();
            page.close().await;
        }).await;
        assert_eq!(used_ago(browser, 7).is_some(), used, "{asker:?}");
    }
}
