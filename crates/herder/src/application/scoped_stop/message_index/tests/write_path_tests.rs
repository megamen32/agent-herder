use super::*;

    /// Several owners write one store. A neighbour that holds the gate for a
    /// moment must delay an index write, not lose it.
    fn while_gate_is_briefly_held<T>(fixture: &Fixture, write: impl FnOnce() -> T) -> T {
        let gate = fixture.root.path().join("gate");
        let meta = fs::metadata(&gate).unwrap();
        let guard = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                drop(guard);
            });
            write()
        })
    }

    #[test]
    fn index_writes_wait_for_a_briefly_busy_gate() {
        let fixture = Fixture::new();
        let snapshot = while_gate_is_briefly_held(&fixture, || {
            fixture.authority.index_transcript_snapshot(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                "first",
                r#"[{"id":"a","role":"user","text":"needle"}]"#,
                false,
            )
        });
        assert_eq!(snapshot.unwrap(), crate::search::index::IndexOutcome::Updated);
        let messages = while_gate_is_briefly_held(&fixture, || {
            fixture.authority.observe_session_messages(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                &[row("a"), row("b")],
                true,
            )
        });
        assert!(messages.unwrap() > 0);
    }

    #[test]
    fn a_store_without_the_message_index_says_so_instead_of_empty() {
        let fixture = Fixture::with_schema(4);
        for request in [fixture.search(&fixture.session.0), fixture.last()] {
            let result = fixture
                .authority
                .indexed_session_call(&fixture.identity, &fixture.grants, &fixture.instance, &request)
                .unwrap();
            let answer = payload(result);
            assert_eq!(answer["code"], "index_upgrade_required");
            assert!(answer["message"].as_str().unwrap().contains("upgrade-search"));
        }
    }
