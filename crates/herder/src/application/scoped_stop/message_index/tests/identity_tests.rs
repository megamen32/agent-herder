use super::*;

    #[test]
    fn inferred_ids_reserve_explicit_ids_and_reject_ambiguous_text() {
        let saved = |ids: &[&str]| {
            ids.iter()
                .map(|id| (id.to_string(), "user".into(), "same".into()))
                .collect::<Vec<_>>()
        };
        for (incoming, existing, expected) in [
            (vec!["a", "position:2"], vec!["a"], vec!["a", "position:2"]),
            (vec!["position:1"], vec!["a", "b"], vec!["position:1"]),
            (
                vec!["position:1", "position:2"],
                vec!["a"],
                vec!["position:1", "position:2"],
            ),
            (vec!["position:1"], vec!["a"], vec!["a"]),
        ] {
            let mut rows = incoming
                .iter()
                .map(|id| {
                    let mut value = row(id);
                    value.text = "same".into();
                    value
                })
                .collect::<Vec<_>>();
            let positional: Vec<_> = incoming.iter().map(|id| id.starts_with("position:")).collect();
            reuse_unique_native_ids(&mut rows, &positional, &saved(&existing));
            assert_eq!(
                rows.iter()
                    .map(|row| row.message_id.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
        let mut rows = vec![row("position:native"), row("position:2")];
        for row in &mut rows { row.text = "same".into(); }
        reuse_unique_native_ids(&mut rows, &[false, true], &saved(&["position:native", "position:saved"]));
        assert_eq!(rows[0].message_id, "position:native");
        assert_eq!(rows[1].message_id, "position:saved");
    }

    #[test]
    fn inferred_identity_never_inherits_completion_proof_from_text_alone() {
        let fixture = Fixture::new();
        let mut saved = row("native-answer");
        saved.role = "assistant".into();
        saved.text = "same".into();
        saved.is_final = true;
        fixture
            .authority
            .observe_session_messages(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                &[saved],
                true,
            )
            .unwrap();
        fixture
            .authority
            .observe_transcript(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                br#"[{"role":"assistant","text":"same"}]"#,
                true,
            )
            .unwrap();
        let result = fixture
            .authority
            .indexed_session_call(
                &fixture.identity,
                &fixture.grants,
                &fixture.instance,
                &fixture.last(),
            )
            .unwrap();
        assert_eq!(payload(result)["code"], "no_completed_assistant");
    }

    #[test]
    fn snapshot_deletion_is_reported_once_and_uses_the_checked_writer() {
        let fixture = Fixture::new();
        let index = |snapshot, content| {
            fixture
                .authority
                .index_transcript_snapshot(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    snapshot,
                    content,
                    false,
                )
                .unwrap()
        };
        assert_eq!(
            index("first", r#"[{"id":"a","role":"user","text":"first"}]"#),
            crate::search::index::IndexOutcome::Updated
        );
        assert_eq!(
            index("empty", "[]"),
            crate::search::index::IndexOutcome::Updated
        );
        assert_eq!(
            index("empty-repeat", "[]"),
            crate::search::index::IndexOutcome::Unchanged
        );
    }
