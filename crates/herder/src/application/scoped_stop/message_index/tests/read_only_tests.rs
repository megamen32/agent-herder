use super::*;

#[tokio::test]
async fn readonly_snapshot_does_not_observe_or_write_messages() {
    let fixture = Fixture::new();
    let calls = Arc::new(AtomicUsize::new(0));
    struct SnapshotReader(Arc<AtomicUsize>);
    impl ScopedMessageReader for SnapshotReader {
        fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> { panic!("bounded page must not be used") }
        fn read_message_snapshot(&mut self, _: &SessionAddress) -> Result<Option<Vec<Value>>, ()> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(Some(vec![json!({"id":"a1","role":"assistant","text":"new"})]))
        }
    }
    let app = ScopedReadApplication::new(fixture.authority.clone(), fixture.instance.clone(), fixture.grants.clone(), SnapshotReader(calls.clone()));
    let count = || fixture.authority.read_snapshot().unwrap().connection().query_row("SELECT count(*) FROM session_search_messages", [], |row| row.get::<_, i64>(0)).unwrap();
    let before = count();
    let request = catalog::Request::Session(catalog::Session::Messages {session_ref: fixture.session.0.clone(), cursor: Some("message-read-only-v1".into())});
    let result = app.call(&fixture.identity, request).await.unwrap();
    assert_ne!(result.is_error, Some(true));
    assert_eq!(result.structured_content.unwrap()["page"]["complete"], true);
    app.finish_index_observation().await;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(count(), before);
}
