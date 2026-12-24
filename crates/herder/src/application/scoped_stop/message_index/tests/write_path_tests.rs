use super::*;
use crate::store::authority::{self, AuthorityStore};

    /// Several owners write one store. A neighbour that holds the writer for a
    /// moment must delay an index write, not lose it. The neighbour lets go only
    /// after it has seen the write arrive and find the store busy.
    fn while_store_is_briefly_held<T>(fixture: &Fixture, write: impl FnOnce() -> T) -> T {
        let db = fixture.root.path().join("state.db");
        let file = fs::metadata(&db).unwrap();
        authority::register(&db, (file.dev(), file.ino())).unwrap();
        let arrivals = || {
            let stats = authority::store(&db).stats().unwrap();
            stats.waits + stats.writer_try_busy
        };
        let held = fixture.authority.lock().unwrap();
        let before = arrivals();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while arrivals() == before {
                    std::thread::yield_now();
                }
                drop(held);
            });
            write()
        })
    }

    #[test]
    fn index_writes_wait_for_a_briefly_busy_store() {
        let fixture = Fixture::new();
        let snapshot = while_store_is_briefly_held(&fixture, || {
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
        let messages = while_store_is_briefly_held(&fixture, || {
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
