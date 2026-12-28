use super::*;

    #[test]
    fn later_disconnected_tail_advances_last_but_an_older_tail_does_not() {
        let fixture = Fixture::new();
        let observed = |id: &str, stamp: &str| IndexedMessage {
            message_id: id.into(),
            message_no: 1,
            role: "assistant".into(),
            text: id.into(),
            finished_at: Some(stamp.into()),
            timestamp_ms: None,
            is_final: true,
        };
        let observe = |rows: &[IndexedMessage]| {
            fixture
                .authority
                .observe_session_messages(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    rows,
                    false,
                )
                .unwrap()
        };
        observe(&[observed("first", "2026-12-10T10:00:00Z")]);
        observe(&[observed("later", "2026-12-10T11:00:00Z")]);
        observe(&[observed("older", "2026-12-09T10:00:00Z")]);
        let result = fixture
            .authority
            .indexed_session_call(
                &fixture.identity,
                &fixture.grants,
                &fixture.instance,
                &fixture.last(),
            )
            .unwrap();
        assert_eq!(payload(result)["text"], "later");
    }

    #[test]
    fn omitted_finality_preserves_proof_but_explicit_intermediate_revokes_it() {
        let fixture = Fixture::new();
        let observe = |value: Value| {
            fixture
                .authority
                .observe_message_observations(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    &observation::message_observations(&[value]),
                    false,
                )
                .unwrap()
        };
        observe(
            json!({"id":"a","role":"assistant","text":"same","phase":"stop","completed":1700000000000_i64}),
        );
        observe(json!({"id":"a","role":"assistant","text":"same"}));
        let call = || {
            fixture
                .authority
                .indexed_session_call(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.instance,
                    &fixture.last(),
                )
                .unwrap()
        };
        assert_eq!(payload(call())["text"], "same");
        observe(
            json!({"id":"a","role":"assistant","text":"same","phase":"final","completionStatus":"in_progress","endTurn":false}),
        );
        assert_eq!(payload(call())["code"], "no_completed_assistant");
    }

    #[test]
    fn partial_positional_rows_never_replace_old_messages_and_complete_empty_clears() {
        let fixture = Fixture::new();
        let observe = |source: &[u8], complete| {
            fixture
                .authority
                .observe_transcript(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    source,
                    complete,
                )
                .unwrap()
        };
        observe(
            br#"[{"role":"assistant","text":"original","phase":"stop","completed":1700000000000}]"#,
            true,
        );
        observe(br#"[{"role":"assistant","text":"unrelated tail","phase":"stop","completed":1700000100000}]"#,false);
        observe(b"broken {", true);
        let call = || {
            fixture
                .authority
                .indexed_session_call(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.instance,
                    &fixture.last(),
                )
                .unwrap()
        };
        assert_eq!(payload(call())["text"], "original");
        observe(b"[]", true);
        assert_eq!(payload(call())["code"], "no_completed_assistant");
    }

    #[test]
    fn membership_is_rechecked_in_the_content_transaction_after_grant_creation() {
        let fixture = Fixture::new();
        fixture
            .authority
            .observe_session_messages(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                &[row("needle")],
                true,
            )
            .unwrap();
        let result = fixture
            .authority
            .indexed_session_call_with_membership(
                &fixture.identity,
                &fixture.grants,
                &fixture.instance,
                &fixture.search(&fixture.session.0),
                |connection, session| {
                    assert!(!connection.is_autocommit());
                    assert_eq!(session, &fixture.session);
                    Ok(false)
                },
            )
            .unwrap();
        assert_eq!(payload(result)["code"], "session_unavailable");
    }

    #[test]
    fn anchored_partial_window_retains_a_new_message_between_saved_answers() {
        let fixture = Fixture::new();
        let answer = |id: &str, finished: &str| IndexedMessage {
            message_id: id.into(),
            message_no: 0,
            role: "assistant".into(),
            text: id.into(),
            finished_at: Some(finished.into()),
            timestamp_ms: None,
            is_final: true,
        };
        let first = answer("a1", "2026-12-10T00:00:00Z");
        let second = answer("a2", "2026-12-10T00:01:00Z");
        let observe = |rows: &[IndexedMessage], complete| {
            fixture.authority.observe_session_messages(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                rows,
                complete,
            )
        };
        let mut initial: Vec<_> = (1..100).map(|id| row(&format!("old-{id}"))).collect();
        initial.push(first.clone());
        observe(&initial, true).unwrap();
        fixture
            .authority
            .enrich_session_messages(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                &[first.clone(), second.clone()],
            )
            .unwrap();
        let db = Connection::open(fixture.root.path().join("state.db")).unwrap();
        let saved_order = || {
            db.prepare(
                "SELECT message_id,message_no FROM session_search_messages \
                 WHERE message_id IN ('a1','u2','a2') ORDER BY message_no",
            )
            .unwrap()
            .query_map([], |stored| Ok((stored.get::<_, String>(0)?, stored.get::<_, u64>(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
        };
        assert_eq!(saved_order(), [("a1".into(), 100), ("a2".into(), 101)]);
        let mut user = row("u2");
        user.text = "needle followup".into();
        let window = [first, user, second];
        let result = observe(&window, false);
        assert!(result.is_ok(), "the anchored partial page must be accepted: {result:?}");
        assert_eq!(
            saved_order(),
            [("a1".into(), 100), ("u2".into(), 101), ("a2".into(), 102)],
            "the full window proves the missing user's place between its saved anchors",
        );
        let search = payload(
            fixture
                .authority
                .indexed_session_call(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.instance,
                    &fixture.search(&fixture.session.0),
                )
                .unwrap(),
        );
        assert_eq!(search["matches"].as_array().unwrap().len(), 1);
        assert!(search["matches"][0]["snippet"].as_str().unwrap().contains("needle"));
        assert_eq!(search["matches"][0]["message_no"], 101);
        assert_eq!(search["coverage"], "partial");
        let last = payload(
            fixture
                .authority
                .indexed_session_call(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.instance,
                    &fixture.last(),
                )
                .unwrap(),
        );
        assert_eq!(last["text"], "a2");
        assert_eq!(last["message_no"], 102);
        assert_eq!(observe(&window, false).unwrap(), 0);
    }

    #[test]
    fn ambiguous_partial_window_preserves_only_confirmed_updates() {
        for anchored in [true, false] {
            let fixture = Fixture::new();
            let observe = |rows: &[IndexedMessage], complete| {
                fixture.authority.observe_session_messages(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    rows,
                    complete,
                )
            };
            observe(&[row("a1"), row("a2"), row("outside")], true).unwrap();
            let mut first = row("a1");
            first.text = "confirmed first update".into();
            let mut second = row("a2");
            second.text = "confirmed second update".into();
            let unknown = row("unplaced");
            let window = if anchored {
                vec![second, unknown, first]
            } else {
                vec![unknown]
            };
            let result = observe(&window, false);
            assert!(result.is_ok(), "confirmed rows remain usable: {result:?}");
            let db = Connection::open(fixture.root.path().join("state.db")).unwrap();
            let saved = db
                .prepare(
                    "SELECT message_id,message_no,content FROM session_search_messages \
                     WHERE message_no>0 ORDER BY message_no",
                )
                .unwrap()
                .query_map([], |stored| {
                    Ok((
                        stored.get::<_, String>(0)?,
                        stored.get::<_, u64>(1)?,
                        stored.get::<_, String>(2)?,
                    ))
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                saved,
                [
                    (
                        "a1".into(),
                        1,
                        if anchored { "confirmed first update" } else { "a1" }.into(),
                    ),
                    (
                        "a2".into(),
                        2,
                        if anchored { "confirmed second update" } else { "a2" }.into(),
                    ),
                    ("outside".into(), 3, "outside".into()),
                ],
                "contradictory anchors or no anchor cannot allocate an unknown row",
            );
        }
    }

    #[test]
    fn ordered_page_restores_a_user_before_a_sparse_completed_answer() {
        let fixture = Fixture::new();
        let final_row = |id: &str, finished: &str| IndexedMessage {
            message_id: id.into(), message_no: 0, role: "assistant".into(),
            text: id.into(), finished_at: Some(finished.into()), timestamp_ms: None,
            is_final: true,
        };
        let first = final_row("a1", "2026-12-10T00:00:00Z");
        let second = final_row("a2", "2026-12-10T00:01:00Z");
        let mut initial: Vec<_> = (1..100).map(|id| row(&format!("old-{id}"))).collect();
        initial.push(first.clone());
        fixture.authority.observe_session_messages(
            &fixture.identity, &fixture.grants, &fixture.session, &fixture.instance,
            &initial, true,
        ).unwrap();
        fixture.authority.enrich_session_messages(
            &fixture.identity, &fixture.grants, &fixture.session, &fixture.instance,
            &[first, second.clone()],
        ).unwrap();
        let mut user = row("u2");
        user.text = "needle followup".into();
        let result = fixture.authority.observe_session_messages(
            &fixture.identity, &fixture.grants, &fixture.session, &fixture.instance,
            &[user, second], false,
        );
        assert!(result.is_ok(), "a native ordered page must restore the omitted user: {result:?}");
        let db = Connection::open(fixture.root.path().join("state.db")).unwrap();
        let saved: Vec<(String, u64)> = db.prepare(
            "SELECT message_id,message_no FROM session_search_messages WHERE message_id IN ('a1','u2','a2') ORDER BY message_no",
        ).unwrap().query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(saved, [("a1".into(), 100), ("u2".into(), 101), ("a2".into(), 102)]);
        let search = payload(fixture.authority.indexed_session_call(
            &fixture.identity, &fixture.grants, &fixture.instance,
            &fixture.search(&fixture.session.0),
        ).unwrap());
        assert!(search["matches"][0]["snippet"].as_str().unwrap().contains("needle"));
        assert_eq!(search["matches"][0]["message_no"], 101);
        let answer = payload(fixture.authority.indexed_session_call(
            &fixture.identity, &fixture.grants, &fixture.instance, &fixture.last(),
        ).unwrap());
        assert_eq!(answer["text"], "a2");
        assert_eq!(answer["message_no"], 102);
    }

    #[test]
    fn sparse_completed_turns_extend_last_without_inventing_finish_times() {
        let fixture = Fixture::new();
        let final_row = |id: &str| IndexedMessage {
            message_id: id.into(),
            message_no: 1,
            role: "assistant".into(),
            text: id.into(),
            finished_at: None,
            timestamp_ms: None,
            is_final: true,
        };
        let observe = |rows: &[IndexedMessage]| {
            fixture
                .authority
                .enrich_session_messages(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    rows,
                )
                .unwrap()
        };
        assert_eq!(observe(&[row("user"), final_row("first")]), 1);
        assert_eq!(
            observe(&[final_row("first"), row("new user"), final_row("second")]),
            1
        );
        assert_eq!(
            observe(&[final_row("first"), final_row("second")]),
            0,
            "unchanged summaries perform no content updates"
        );
        assert_eq!(
            observe(&[final_row("unanchored older")]),
            0,
            "a disconnected summary cannot prove order without timestamps"
        );
        let result = fixture
            .authority
            .indexed_session_call(
                &fixture.identity,
                &fixture.grants,
                &fixture.instance,
                &fixture.last(),
            )
            .unwrap();
        let last = payload(result);
        assert_eq!(last["text"], "second");
        assert_eq!(last["message_no"], 2);
        assert!(last["finished_at"].is_null());
    }

    #[test]
    fn native_creation_time_survives_text_revision_without_reusing_finality() {
        let fixture = Fixture::new();
        let observe = |value: Value| {
            fixture
                .authority
                .observe_message_observations(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    &observation::message_observations(&[value]),
                    false,
                )
                .unwrap()
        };
        observe(
            json!({"id":"a","role":"assistant","text":"old","timestamp":"2026-12-10T12:00:00Z","phase":"stop","completed":1796904000000_i64}),
        );
        observe(json!({"id":"a","role":"assistant","text":"revised","phase":"commentary"}));
        let writer = fixture.authority.read_snapshot().unwrap();
        let (timestamp, finality): (Option<i64>, bool) = writer
            .connection()
            .query_row(
                "SELECT timestamp_ms,is_final FROM session_search_messages WHERE message_id='a'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(timestamp, Some(1796904000000));
        assert!(!finality);
    }
