use super::*;

#[tokio::test]
async fn readonly_snapshot_does_not_observe_or_write_messages() {
    let fixture = Fixture::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let app = ScopedReadApplication::new(fixture.authority.clone(), fixture.instance.clone(), fixture.grants.clone(), Reader {
        page: Arc::new(Mutex::new(json!({"messages":[{"id":"a1","role":"assistant","text":"new"}],"next_cursor":null,"complete":true}))),
        calls: calls.clone(),
    });
    let count = || fixture.authority.read_snapshot().unwrap().connection().query_row("SELECT count(*) FROM session_search_messages", [], |row| row.get::<_, i64>(0)).unwrap();
    let before = count();
    let request = catalog::Request::Session(catalog::Session::Messages {session_ref: fixture.session.0.clone(), cursor: Some("message-read-only-v1".into()), last: None });
    let result = app.call(&fixture.identity, request).await.unwrap();
    assert_ne!(result.is_error, Some(true));
    app.finish_index_observation().await;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(count(), before);
}
