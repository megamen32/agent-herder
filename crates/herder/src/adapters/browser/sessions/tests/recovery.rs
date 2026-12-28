use super::*;
use std::sync::{Arc, Mutex, atomic::Ordering};

#[test]
fn chatgpt_recovery_accepts_all_provider_draft_id_forms() {
    let suffix = "11111111-1111-4111-8111-111111111111";
    for id in [
        format!("chatgpt::draft%3A{suffix}"),
        format!("draft:{suffix}"),
        format!("chatgpt::draft:{suffix}"),
    ] {
        assert!(matches!(
            Provider::ChatGpt.parse_id(&id).unwrap(),
            SessionId::Draft(key) if key == format!("draft:{suffix}")
        ));
    }
}

#[test]
fn chatgpt_recovery_without_an_attempt_is_empty() {
    let draft = Draft {
        id: "draft:11111111-1111-4111-8111-111111111111".into(),
        title: "test".into(),
        state: DraftState::Uncertain,
        remote_id: None,
        target_id: None,
        first_message: None,
        zai_attempt: None,
        chatgpt_attempt: None,
    };
    assert!(Sessions::recovery_attempt(&draft, "input").is_none());
}

#[test]
fn chatgpt_recovery_requires_the_exact_attempt_input() {
    let draft = Draft {
        id: "draft:11111111-1111-4111-8111-111111111111".into(),
        title: "test".into(),
        state: DraftState::Uncertain,
        remote_id: None,
        target_id: None,
        first_message: None,
        zai_attempt: None,
        chatgpt_attempt: Some(ChatGptAttempt {
            input: "input-1".into(),
            text: "same text".into(),
            ticket: Some("ticket-1".into()),
            remote: Some("11111111-1111-4111-8111-111111111111".into()),
            target: "bezbrowser-tab-1".into(),
            boundary: vec!["before-message".into()],
            binding: "a".repeat(64),
        }),
    };
    assert!(Sessions::recovery_attempt(&draft, "input-1").is_some());
    assert!(Sessions::recovery_attempt(&draft, "input-2").is_none());
}

#[test]
fn chatgpt_recovery_keeps_target_and_witness_ticket_without_a_route() {
    let draft = Draft {
        id: "draft:11111111-1111-4111-8111-111111111111".into(),
        title: "late route".into(),
        state: DraftState::Uncertain,
        remote_id: None,
        target_id: None,
        first_message: None,
        zai_attempt: None,
        chatgpt_attempt: Some(ChatGptAttempt {
            input: "input-1".into(),
            text: "same text".into(),
            ticket: Some("ticket-1".into()),
            remote: None,
            target: "bezbrowser-tab-1".into(),
            boundary: vec![],
            binding: "a".repeat(64),
        }),
    };
    let attempt = Sessions::recovery_attempt(&draft, "input-1").unwrap();
    assert_eq!(attempt.target, "bezbrowser-tab-1");
    assert_eq!(attempt.ticket.as_deref(), Some("ticket-1"));
    assert_eq!(attempt.remote, None);
}

#[test]
fn chatgpt_recovery_rejects_historical_duplicate_by_boundary() {
    let rows = json!([
        {"id":"old","role":"user","text":"same"},
        {"id":"assistant","role":"assistant","text":"answer"},
        {"id":"new","role":"user","text":"same"}
    ]);
    assert_eq!(
        Sessions::exact_chatgpt_row(&rows, "same", &["old".into()]).unwrap()["id"],
        "new"
    );
    assert!(
        Sessions::exact_chatgpt_row(
            &json!([{"id":"old","role":"user","text":"same"}]),
            "same",
            &["old".into()]
        )
        .is_none()
    );
}

#[test]
fn chatgpt_recovery_keeps_polling_after_a_stale_successful_read() {
    let boundary = vec!["old".into()];
    let stale = json!([{"id":"old","role":"user","text":"same"}]);
    let present = json!([
        {"id":"old","role":"user","text":"same"},
        {"id":"new","role":"user","text":"same"}
    ]);
    assert!(Sessions::exact_chatgpt_row(&stale, "same", &boundary).is_none());
    assert_eq!(
        Sessions::exact_chatgpt_row(&present, "same", &boundary).unwrap()["id"],
        "new"
    );
}

#[test]
fn chatgpt_recovery_normalizes_readback_and_accepts_image_only_rows() {
    let boundary = Vec::new();
    let rows = json!([
        {"id":"text","role":"user","text":"  same  "},
        {"id":"image","role":"user","text":"[Изображение]",
         "attachments":[{"id":"file","image":true}]}
    ]);
    assert_eq!(
        Sessions::exact_chatgpt_row(&rows, "same\n", &boundary).unwrap()["id"],
        "text"
    );
    assert_eq!(
        Sessions::exact_chatgpt_row(&rows, "", &boundary).unwrap()["id"],
        "image"
    );
}

#[test]
fn unknown_cleanup_closes_chatgpt_but_keeps_zai_target() {
    assert!(should_close_unknown_target(Provider::ChatGpt));
    assert!(!should_close_unknown_target(Provider::Zai));
}

#[test]
fn uncertain_first_send_releases_the_previous_writer_before_replacement() {
    let source = include_str!("../first_send.rs");
    assert!(source.contains(
        "timeout_at(deadline + CLEANUP_BUDGET, self.release_writer()).await;\n                    self.writer = Some((remote, fresh));"
    ));
}

#[test]
fn message_reads_follow_the_bound_writer_route() {
    assert!(writer_owns_route(Some("chat"), "chat"));
    assert!(!writer_owns_route(Some("other"), "chat"));
    assert!(!writer_owns_route(None, "chat"));
}
fn writer_activity_browser(
    activities: &[&'static str],
    matched: bool,
    anchor_activity_error: bool,
    release_gate: Option<Arc<ReleaseGate>>,
) -> Arc<ActivityBrowser> {
    Arc::new(ActivityBrowser {
        calls: Mutex::new(Vec::new()),
        activities: Mutex::new(activities.iter().copied().collect()),
        available:true, matched, parallel_calls:true, hint_tab:2,
        next_tab:std::sync::atomic::AtomicU64::new(1),
        anchor_activity_error, release_gate, observe_gate: None,
    })
}

#[tokio::test(flavor = "current_thread")]
async fn retired_hint_release_does_not_hold_native_activity_and_close_is_bounded() {
    let home=tempfile::tempdir().unwrap();
    let gate=Arc::new(ReleaseGate::default());
    let browser=writer_activity_browser(&["busy","busy"],false,false,Some(gate.clone()));
    let config=activity_config(home.path(),browser.clone());
    let mut sessions=Sessions::open(&config).await.unwrap();
    let writer=crate::adapters::browser::tab_open::open(&config, crate::adapters::browser::tab_choice::Intent::Fresh).await.unwrap();
    sessions.writer=Some((TEST_REMOTE.into(),writer));
    let first=sessions.activity(&config,TEST_REMOTE,None).await.unwrap();
    sessions.answer_ready.as_mut().unwrap().active.as_mut().unwrap().refresh(true).await;
    sessions.release_writer().await;
    gate.armed.store(true,Ordering::SeqCst);

    let foreground=tokio::spawn(async move {
        let observed=sessions.activity(&config,TEST_REMOTE,None).await;
        (sessions,observed)
    });
    let entered=tokio::time::timeout(Duration::from_secs(5),gate.entered.notified()).await.is_ok();
    // On this current-thread test runtime, a release spawned by the query
    // cannot enter until that query has returned from its non-yielding tail.
    let returned_before_release=foreground.is_finished();
    if !returned_before_release { gate.open(); }
    let (mut sessions,observed)=foreground.await.unwrap();
    let tracked=sessions.retired_releases.len();
    let bounded=sessions.wait_retired_releases(Instant::now()).await.is_err();
    // Release the private fake even on the old, blocking production path.
    gate.open();
    let drained=sessions.wait_retired_releases(Instant::now()+Duration::from_secs(5)).await;
    sessions.prepare_close().await.unwrap();
    sessions.close().await;
    assert_eq!(first,BrowserActivity::Busy);
    assert_eq!(observed.unwrap(),BrowserActivity::Busy);
    assert!(entered);
    assert!(returned_before_release,"native activity must return while the old tab release is held");
    assert_eq!(tracked,1);
    assert!(bounded,"explicit close must retain a still-running release after its budget");
    assert!(drained.is_ok());
    assert_eq!(browser.calls.lock().unwrap().iter().filter(|(tool,args)|tool=="browser_tab_release"&&args["tabId"]==2).count(),1);
}

#[tokio::test]
async fn failed_optional_recheck_keeps_the_same_writer_for_the_next_request() {
    let home=tempfile::tempdir().unwrap();
    let browser=writer_activity_browser(&["busy","busy","fixture_error","busy"],true,true,None);
    let config=activity_config(home.path(),browser.clone());
    let mut sessions=Sessions::open(&config).await.unwrap();
    let writer=crate::adapters::browser::tab_open::open(&config, crate::adapters::browser::tab_choice::Intent::Fresh).await.unwrap();
    let target=writer.target().to_owned();
    sessions.writer=Some((TEST_REMOTE.into(),writer));
    let first=sessions.activity(&config,TEST_REMOTE,None).await;
    sessions.answer_ready.as_mut().unwrap().active.as_mut().unwrap().refresh(true).await;
    let second=sessions.activity(&config,TEST_REMOTE,None).await;
    let retained=sessions.writer.as_ref().is_some_and(|(route,page)|route==TEST_REMOTE&&page.target()==target.as_str());
    let third=sessions.activity(&config,TEST_REMOTE,None).await;
    let native_tabs=browser.calls.lock().unwrap().iter().filter(|(_,args)|args["params"]["expression"].as_str()
        .is_some_and(|expression|expression.contains("herder.chatgpt.activity")))
        .map(|(_,args)|args["tabId"].clone()).collect::<Vec<_>>();
    if let Some(active)=sessions.answer_ready.as_mut().and_then(|hint|hint.active.as_mut()) {
        active.refresh(true).await;
    }
    sessions.prepare_close().await.unwrap();
    sessions.close().await;
    assert!(matches!(first,Ok(BrowserActivity::Busy)));
    assert!(matches!(second,Ok(BrowserActivity::Busy)));
    assert!(retained,"an optional read error cannot evict the successful writer");
    assert!(matches!(third,Ok(BrowserActivity::Busy)));
    assert_eq!(native_tabs,vec![json!(2),json!(2),json!(2),json!(2)]);
}

#[tokio::test(flavor = "current_thread")]
async fn shutdown_budget_retains_pending_observer_and_its_tab_for_retry() {
    use std::{future::{Future, poll_fn}, task::Poll};

    let home = tempfile::tempdir().unwrap();
    let gate = Arc::new(ReleaseGate::default());
    gate.armed.store(true, Ordering::SeqCst);
    let mut browser = writer_activity_browser(&["busy"], false, false, None);
    Arc::get_mut(&mut browser).unwrap().observe_gate = Some(gate.clone());
    let config = activity_config(home.path(), browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let writer = crate::adapters::browser::tab_open::open(&config, crate::adapters::browser::tab_choice::Intent::Fresh).await.unwrap();
    let target = writer.target().to_owned();
    sessions.writer = Some((TEST_REMOTE.into(), writer));
    let activity = sessions.activity(&config, TEST_REMOTE, None).await;
    let entered = tokio::time::timeout(Duration::from_secs(5), gate.entered.notified()).await.is_ok();
    // The observer owns the writer's lease after it ceases being the active writer.
    sessions.release_writer().await;
    tokio::time::pause();
    let result = {
        let close = sessions.prepare_close();
        tokio::pin!(close);
        let initial = poll_fn(|cx| Poll::Ready(close.as_mut().poll(cx))).await;
        match initial {
            Poll::Ready(result) => Some(result),
            Poll::Pending => {
                tokio::time::advance(CLEANUP_BUDGET + Duration::from_millis(1)).await;
                match poll_fn(|cx| Poll::Ready(close.as_mut().poll(cx))).await {
                    Poll::Ready(result) => Some(result),
                    Poll::Pending => None,
                }
            }
        }
    };
    let retained = sessions.answer_ready.as_ref().is_some_and(|hint| {
        hint.active.is_some() && hint.retired.iter().any(|page| page.target() == target.as_str())
    });
    let released_early = browser.calls.lock().unwrap().iter().any(|(tool, args)| {
        tool == "browser_tab_release" && args["tabId"] == 2
    });
    // Open the fake before any assertion, including the expected RED result.
    gate.open();
    tokio::time::resume();
    let retried = sessions.prepare_close().await;
    sessions.close().await;
    let calls = browser.calls.lock().unwrap();
    let observes = calls.iter().filter(|(_, args)| args["params"]["expression"].as_str()
        .is_some_and(|s| s.contains("herder.answer_ready.observe"))).count();
    let releases = calls.iter().filter(|(tool, args)| tool == "browser_tab_release" && args["tabId"] == 2).count();
    assert!(entered);
    assert!(matches!(activity, Ok(BrowserActivity::Busy)));
    assert!(matches!(result, Some(Err(RpcError::Unavailable))), "shutdown must return Unavailable at its budget, not wait on the observer");
    assert!(retained, "the unresolved observer and its target must remain owned");
    assert!(!released_early);
    assert!(retried.is_ok());
    assert_eq!(observes, 1);
    assert_eq!(releases, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn shutdown_uses_remaining_observer_budget_for_page_release() {
    use std::{future::{Future, poll_fn}, task::Poll};

    let home = tempfile::tempdir().unwrap();
    let observe = Arc::new(ReleaseGate::default());
    let release = Arc::new(ReleaseGate::default());
    observe.armed.store(true, Ordering::SeqCst);
    release.armed.store(true, Ordering::SeqCst);
    let mut browser = writer_activity_browser(&["busy"], false, false, Some(release.clone()));
    Arc::get_mut(&mut browser).unwrap().observe_gate = Some(observe.clone());
    let config = activity_config(home.path(), browser.clone());
    let mut current = Sessions::open(&config).await.unwrap();
    let writer = crate::adapters::browser::tab_open::open(&config, crate::adapters::browser::tab_choice::Intent::Fresh).await.unwrap();
    current.writer = Some((TEST_REMOTE.into(), writer));
    let activity = current.activity(&config, TEST_REMOTE, None).await;
    let entered = tokio::time::timeout(Duration::from_secs(5), observe.entered.notified()).await.is_ok();
    let anchor = current.anchor.target().to_owned();
    let mut sessions = Some(current);
    let mut closing = CloseProgress::default();
    tokio::time::pause();
    let (entered_release, result) = {
        let close = closing.shutdown(&mut sessions);
        tokio::pin!(close);
        let initial = poll_fn(|cx| Poll::Ready(close.as_mut().poll(cx))).await;
        match initial {
            Poll::Ready(result) => (false, Some(result)),
            Poll::Pending => {
                tokio::time::advance(CLEANUP_BUDGET - Duration::from_secs(1)).await;
                observe.open();
                tokio::select! {
                    result = &mut close => (false, Some(result)),
                    _ = release.entered.notified() => {
                        tokio::time::advance(Duration::from_secs(1) + Duration::from_millis(1)).await;
                        let result = match poll_fn(|cx| Poll::Ready(close.as_mut().poll(cx))).await {
                            Poll::Ready(result) => Some(result),
                            Poll::Pending => None,
                        };
                        (true, result)
                    }
                }
            }
        }
    };
    let retained = closing.active() && sessions.as_ref().is_some_and(|s| s.anchor.target() == anchor.as_str());
    // Release both fakes before assertions, even if the initial wait failed.
    observe.open();
    release.open();
    tokio::time::resume();
    let retry = closing.shutdown(&mut sessions).await;
    let calls = browser.calls.lock().unwrap();
    let observes = calls.iter().filter(|(_, args)| args["params"]["expression"].as_str()
        .is_some_and(|s| s.contains("herder.answer_ready.observe"))).count();
    let releases = calls.iter().filter(|(tool, args)| tool == "browser_tab_release" && args["tabId"] == 2).count();
    assert!(entered && entered_release);
    assert!(matches!(activity, Ok(BrowserActivity::Busy)));
    assert!(matches!(result, Some(Err(RpcError::Unavailable))), "page release must not get a fresh budget after nine seconds of observer cleanup");
    assert!(retained, "unfinished close must retain its remaining pages");
    assert!(retry.is_ok());
    assert!(!closing.active() && sessions.is_none());
    assert_eq!((observes, releases), (1, 1));
}

#[tokio::test(flavor = "current_thread")]
async fn eof_preserves_observer_owner_until_cleanup_finishes() {
    use std::{future::{Future, poll_fn}, task::Poll};
    let home = tempfile::tempdir().unwrap();
    let gate = Arc::new(ReleaseGate::default());
    gate.armed.store(true, Ordering::SeqCst);
    let mut browser = writer_activity_browser(&["busy"], false, false, None);
    Arc::get_mut(&mut browser).unwrap().observe_gate = Some(gate.clone());
    let config = activity_config(home.path(), browser.clone());
    let mut current = Sessions::open(&config).await.unwrap();
    let writer = crate::adapters::browser::tab_open::open(&config, crate::adapters::browser::tab_choice::Intent::Fresh).await.unwrap();
    current.writer = Some((TEST_REMOTE.into(), writer));
    let activity = current.activity(&config, TEST_REMOTE, None).await;
    let entered = tokio::time::timeout(Duration::from_secs(5), gate.entered.notified()).await.is_ok();
    let mut sessions = Some(current);
    let mut closing = CloseProgress::default();
    tokio::time::pause();
    let (pending, result) = {
        let finish = closing.finish(&mut sessions);
        tokio::pin!(finish);
        let first = poll_fn(|cx| Poll::Ready(finish.as_mut().poll(cx))).await;
        let after = match first {
            Poll::Ready(value) => Poll::Ready(value),
            Poll::Pending => {
                tokio::time::advance(CLEANUP_BUDGET + Duration::from_millis(1)).await;
                poll_fn(|cx| Poll::Ready(finish.as_mut().poll(cx))).await
            }
        };
        gate.open();
        tokio::time::resume();
        match after {
            Poll::Ready(value) => (false, value),
            Poll::Pending => (true, finish.await),
        }
    };
    assert!(entered && matches!(activity, Ok(BrowserActivity::Busy)));
    assert!(pending, "EOF has no caller to retry, so its owner must not disappear at the RPC deadline");
    assert!(result.is_ok());
    assert!(!closing.active() && sessions.is_none());
    let calls = browser.calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|(tool, args)| tool == "browser_tab_release" && args["tabId"] == 2).count(), 1);
}


/// The ordinary ActivityBrowser records all calls. Inject a refusal only for the
/// synthetic writer lease, never the anchor or any unrelated operation.
struct ShutdownReleaseBrowser {
    inner: Arc<ActivityBrowser>,
    refusal: Option<&'static str>,
    tab: u64,
}

impl BrowserMcp for ShutdownReleaseBrowser {
    fn supports_parallel_calls(&self) -> bool {
        self.inner.supports_parallel_calls()
    }

    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        if tool == "browser_tab_release" && args["tabId"] == self.tab
            && let Some(message) = self.refusal
        {
            crate::adapters::browser::schema_check::assert_valid(tool, &args);
            self.inner.calls.lock().unwrap().push((tool.into(), args));
            return Err(ParentSinkError {
                code: if message == "FIXTURE_UNKNOWN" { "browser_chat_transport_unknown" } else { "browser_chat_tool_error" },
                message: message.into(),
                retry_at: None,
                retry_after_ms: None,
            });
        }
        self.inner.call(tool, args)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn shutdown_requires_confirmed_release_of_the_owned_writer() {
    for (refusal, attempts, confirmed) in [
        (None, 1, true),
        (Some("LEASE_REQUIRED"), 1, true),
        (Some("TAB_NOT_FOUND"), 1, true),
        (Some("FIXTURE_TEMPORARY"), 2, false),
        (Some("FIXTURE_UNKNOWN"), 2, false),
    ] {
        let home = tempfile::tempdir().unwrap();
        let browser = writer_activity_browser(&[], false, false, None);
        let mut config = activity_config(home.path(), browser.clone());
        config.bezbrowser = Some(Arc::new(ShutdownReleaseBrowser {
            inner: browser.clone(),
            refusal,
            tab: 2,
        }));
        let mut current = Sessions::open(&config).await.unwrap();
        current.anchor.connection().mark_reusable();
        let writer = crate::adapters::browser::tab_open::open(
            &config,
            crate::adapters::browser::tab_choice::Intent::Fresh,
        ).await.unwrap();
        current.writer = Some((TEST_REMOTE.into(), writer));
        let mut sessions = Some(current);
        let mut closing = CloseProgress::default();
        let result = closing.shutdown(&mut sessions).await;
        let calls = browser.calls.lock().unwrap();
        let releases: Vec<_> = calls.iter()
            .filter(|(tool, args)| tool == "browser_tab_release" && args["tabId"] == 2)
            .map(|(_, args)| args).collect();
        assert_eq!(releases.len(), attempts, "{refusal:?}");
        assert!(releases.iter().all(|args| *args == releases[0]), "{refusal:?}: retry changed lease");
        assert_eq!(releases[0]["leaseId"], "lease-2", "{refusal:?}");
        if confirmed {
            assert!(result.is_ok(), "{refusal:?}: {result:?}");
            assert!(!closing.active() && sessions.is_none(), "{refusal:?}");
        } else {
            assert!(matches!(result, Err(RpcError::Unavailable)), "release remains unconfirmed: {result:?}");
            assert!(closing.active() && sessions.is_none(), "finish remaining pages but preserve the failure");
            assert_eq!(calls.iter().filter(|(tool, args)| tool == "browser_tab_release" && args["tabId"] == 1).count(), 1);
            let count = calls.len();
            drop(calls);
            assert!(matches!(closing.shutdown(&mut sessions).await, Err(RpcError::Unavailable)));
            assert!(matches!(closing.finish(&mut sessions).await, Err(RpcError::Unavailable)));
            assert_eq!(browser.calls.lock().unwrap().len(), count, "terminal failure never replays cleanup");
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn shutdown_reports_unconfirmed_anchor_release_after_writer_cleanup() {
    let home = tempfile::tempdir().unwrap();
    let browser = writer_activity_browser(&[], false, false, None);
    let mut config = activity_config(home.path(), browser.clone());
    config.bezbrowser = Some(Arc::new(ShutdownReleaseBrowser {
        inner: browser.clone(), refusal: Some("FIXTURE_TEMPORARY"), tab: 1,
    }));
    let mut current = Sessions::open(&config).await.unwrap();
    current.anchor.connection().mark_reusable();
    current.writer = Some((TEST_REMOTE.into(), crate::adapters::browser::tab_open::open(
        &config, crate::adapters::browser::tab_choice::Intent::Fresh,
    ).await.unwrap()));
    let mut sessions = Some(current);
    let mut closing = CloseProgress::default();
    assert!(matches!(closing.shutdown(&mut sessions).await, Err(RpcError::Unavailable)));
    assert!(closing.active() && sessions.is_none());
    let calls = browser.calls.lock().unwrap();
    let tabs: Vec<_> = calls.iter().filter(|(tool, _)| tool == "browser_tab_release")
        .map(|(_, args)| args["tabId"].as_u64().unwrap()).collect();
    assert_eq!(tabs, [2, 1, 1]);
    let count = calls.len();
    drop(calls);
    assert!(closing.shutdown(&mut sessions).await.is_err());
    assert!(closing.finish(&mut sessions).await.is_err());
    assert_eq!(browser.calls.lock().unwrap().len(), count);
}

#[tokio::test(flavor = "current_thread")]
async fn shutdown_remembers_retired_release_refusal_even_after_foreground_drain() {
    for drain_before_shutdown in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let browser = writer_activity_browser(&[], false, false, None);
        let mut config = activity_config(home.path(), browser.clone());
        config.bezbrowser = Some(Arc::new(ShutdownReleaseBrowser {
            inner: browser.clone(), refusal: Some("FIXTURE_TEMPORARY"), tab: 2,
        }));
        let mut current = Sessions::open(&config).await.unwrap();
        current.anchor.connection().mark_reusable();
        let retired = crate::adapters::browser::tab_open::open(
            &config, crate::adapters::browser::tab_choice::Intent::Fresh,
        ).await.unwrap();
        current.retired_releases.push(tokio::spawn(retired.release_checked()));
        if drain_before_shutdown {
            current.wait_retired_releases(Instant::now() + CLEANUP_BUDGET).await.unwrap();
            assert!(current.retired_releases.is_empty());
        }
        let mut sessions = Some(current);
        let mut closing = CloseProgress::default();
        assert!(matches!(closing.shutdown(&mut sessions).await, Err(RpcError::Unavailable)));
        assert!(closing.active() && sessions.is_none());
        let calls = browser.calls.lock().unwrap();
        let tabs: Vec<_> = calls.iter().filter(|(tool, _)| tool == "browser_tab_release")
            .map(|(_, args)| args["tabId"].as_u64().unwrap()).collect();
        assert_eq!(tabs, [2, 2, 1]);
        let count = calls.len();
        drop(calls);
        assert!(closing.shutdown(&mut sessions).await.is_err());
        assert!(closing.finish(&mut sessions).await.is_err());
        assert_eq!(browser.calls.lock().unwrap().len(), count);
    }
}
