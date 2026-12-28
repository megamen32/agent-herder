use super::*;

    #[test]
    fn idless_partial_snapshot_uses_legacy_only_until_normalized_rows_exist() {
        let fixture = Fixture::new();
        let index = || {
            fixture
                .authority
                .index_transcript_snapshot(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    "partial",
                    r#"{"role":"user","text":"prefixneedle"}"#,
                    true,
                )
                .unwrap()
        };
        assert_eq!(index(), crate::search::index::IndexOutcome::Updated);
        {
            let writer = fixture.authority.read_snapshot().unwrap();
            let hits: i64 = writer.connection().query_row("SELECT count(*) FROM session_search_fts WHERE session_search_fts MATCH 'prefixneedle'", [], |row| row.get(0)).unwrap();
            assert_eq!(hits, 1);
        }
        fixture
            .authority
            .observe_transcript(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                br#"[{"id":"a","role":"user","text":"normalized"}]"#,
                true,
            )
            .unwrap();
        assert_eq!(index(), crate::search::index::IndexOutcome::Skipped);
        let writer = fixture.authority.read_snapshot().unwrap();
        let text: String = writer
            .connection()
            .query_row(
                "SELECT content FROM session_search_messages WHERE message_id='a'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(text, "normalized");
    }

    #[test]
    fn rolling_tail_keeps_native_positions_and_disconnected_tail_is_not_appended() {
        let known = BTreeMap::from([("b".into(), 2), ("c".into(), 3)]);
        let rows = numbered(&[row("b"), row("c"), row("d")], &known, 4, false, false);
        assert_eq!(
            rows.iter().map(|r| r.message_no).collect::<Vec<_>>(),
            [2, 3, 4]
        );
        assert!(numbered(&[row("older")], &known, 4, false, false).is_empty());
        let full = numbered(&[row("older"), row("b"), row("c")], &known, 4, true, false);
        assert_eq!(
            full.iter().map(|r| r.message_no).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[test]
    fn sparse_partial_window_preserves_reasoning_gaps_and_appends_only_after_latest_anchor() {
        let known = BTreeMap::from([("u1".into(), 1), ("a1".into(), 3)]);
        let rows = numbered(
            &[row("u1"), row("a1"), row("u2"), row("a2")],
            &known,
            4,
            false,
            false,
        );
        assert_eq!(
            rows.iter()
                .map(|row| (row.message_id.as_str(), row.message_no))
                .collect::<Vec<_>>(),
            [("u1", 1), ("a1", 3), ("u2", 4), ("a2", 5)]
        );
        for (incoming, next) in [
            (vec![row("u1"), row("a1"), row("new")], 5),
            (vec![row("a1"), row("u1"), row("new")], 4),
            (vec![row("new"), row("u1"), row("a1")], 4),
        ] {
            let rows = numbered(&incoming, &known, next, false, false);
            assert!(!rows.iter().any(|row| row.message_id == "new"));
        }
    }

    #[test]
    fn partial_native_turn_after_reasoning_gap_remains_searchable_without_renumbering() {
        let fixture = Fixture::new();
        let observe = |rows: &[IndexedMessage], complete| {
            fixture
                .authority
                .observe_session_messages(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    rows,
                    complete,
                )
                .unwrap()
        };
        observe(&[row("u1"), row("reasoning"), row("a1")], true);
        observe(
            &[row("u1"), row("a1"), row("needle u2"), row("needle a2")],
            false,
        );
        let result = payload(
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
        let mut numbers = result["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["message_no"].as_u64().unwrap())
            .collect::<Vec<_>>();
        numbers.sort_unstable();
        assert_eq!(numbers, [4, 5]);
        assert_eq!(result["coverage"], "partial");
        let writer = fixture.authority.read_snapshot().unwrap();
        let reasoning: i64 = writer
            .connection()
            .query_row(
                "SELECT message_no FROM session_search_messages WHERE message_id='reasoning'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(reasoning, 2);
    }

    #[test]
    fn sparse_turn_metadata_only_updates_known_ids_without_renumbering() {
        let known = BTreeMap::from([("a".into(), 12), ("c".into(), 19)]);
        let rows = numbered(
            &[row("a"), row("c"), row("unknown")],
            &known,
            20,
            false,
            true,
        );
        assert_eq!(
            rows.iter().map(|r| r.message_no).collect::<Vec<_>>(),
            [12, 19]
        );
    }
