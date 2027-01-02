use super::*;

#[derive(Default)]
struct SearchReads(AtomicUsize);

fn cached_partial() -> Value {
    json!({
        "hits":[{"session_ref":"session:authorized-fixture","match":"index"}],
        "coverage":"partial",
        "complete":false,
        "has_more":true,
        "next_cursor":"fixture-next-cursor",
        "source":"existing_session_search_index",
    })
}

impl ApplicationPort for SearchReads {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            assert_eq!(identity.caller(), principal().caller());
            let catalog::Request::Search(catalog::Search::Search {
                query,
                project_ref,
                cursor,
            }) = request
            else {
                panic!("only authorized search requests reach the fixture");
            };
            assert_eq!(project_ref.as_deref(), Some("fixture-project"));
            assert_eq!(cursor.as_deref(), Some("fixture-cursor"));
            if query == "cached"
                && crate::application::session_search_budget::current()
                    .and_then(|budget| budget.remaining())
                    .is_some_and(|left| left <= Duration::from_secs(5))
            {
                // A cooperative reader can skip its slow optional refresh and return
                // a previously verified hit with explicit partial coverage.
                return Some(CallToolResult::structured(cached_partial()));
            }
            // Model a native synchronous reader whose call never yields while waiting.
            // An async timeout wrapped directly around this future cannot preempt it.
            std::thread::sleep(Duration::from_secs(6));
            Some(CallToolResult::structured(json!({
                "hits":[{"session_ref":"session:late-fixture"}],"complete":true
            })))
        })
    }
}

async fn search(application: &WorkflowApplication, query: &str) -> Result<Value, String> {
    application
        .execute_immediate(
            "test-run",
            &PendingCall {
                key: "0:herder".into(),
                kind: "herder".into(),
                args: json!({"tool":"search_sessions","args":{
                    "query":query,"project_ref":"fixture-project","cursor":"fixture-cursor"
                }}),
                issued_rev: 0,
            },
        )
        .await
}

#[tokio::test]
async fn workflow_search_keeps_ready_partial_hits_and_paging_under_five_seconds() {
    let directory = tempfile::tempdir().unwrap();
    let port: Arc<dyn ApplicationPort> = Arc::new(SearchReads::default());
    let application = hosted(directory.path(), port.clone());
    assert!(application.attach_reads(port));
    let start = Instant::now();
    let result = search(&application, "cached").await.unwrap();
    assert_eq!(result, cached_partial());
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn workflow_search_does_not_wait_for_an_unresponsive_blocking_reader() {
    let directory = tempfile::tempdir().unwrap();
    let port: Arc<dyn ApplicationPort> = Arc::new(SearchReads::default());
    let application = hosted(directory.path(), port.clone());
    assert!(application.attach_reads(port));
    let start = Instant::now();
    let result = search(&application, "unresponsive").await;
    let elapsed = start.elapsed();
    let error = result.expect_err("a late unverified hit is not a ready answer");
    assert!(error.contains("owner_read_timeout"), "{error}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}

#[tokio::test]
async fn timed_out_workflow_searches_keep_the_worker_slots_until_the_reader_exits() {
    let directory = tempfile::tempdir().unwrap();
    let port = Arc::new(SearchReads::default());
    let application = hosted(directory.path(), port.clone());
    assert!(application.attach_reads(port.clone()));
    let another_workflow = application.clone_for_task();
    let start = Instant::now();
    let (first, second, third) = tokio::join!(
        search(&application, "unresponsive"),
        search(&another_workflow, "unresponsive"),
        search(&application, "unresponsive")
    );
    for result in [first, second, third] {
        assert!(result.unwrap_err().contains("owner_read_timeout"));
    }
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(
        port.0.load(Ordering::SeqCst),
        2,
        "a caller timing out must not free the running reader's slot"
    );
}
