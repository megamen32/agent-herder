use super::*;

    #[test]
    fn literal_fallback_does_not_change_query_limit_semantics() {
        for (is_rag, error_name, retry, code) in [
            (false, "search_query_limit_exceeded", false, "search_query_limit_exceeded"),
            (true, "search_query_limit_exceeded", false, "search_query_limit_exceeded"),
            (false, "fts_syntax", true, "search_unavailable_or_invalid_query"),
            (true, "fts_syntax", false, "search_unavailable_or_invalid_query"),
            (false, "search_query_limit_exceeded_other", true, "search_unavailable_or_invalid_query"),
        ] {
            let policy = search_failure_policy(is_rag, &rusqlite::Error::InvalidParameterName(error_name.into()));
            assert_eq!((policy.retry_literal, policy.code), (retry, code), "{error_name}, rag={is_rag}");
        }
    }

    #[test]
    fn opaque_prefix_budget_preserves_utf8_and_canonical_content() {
        for (text, budget, expected) in [
            ("", 0, ""),
            ("needle", 0, ""),
            ("needle", 6, "needle"),
            ("needle", 4, "need"),
            ("é界", 1, ""),
            ("é界", 2, "é"),
            ("é界", 4, "é"),
            ("é界", 5, "é界"),
            (r#"{ "text" : "needle" }"#, 100, r#"{"text":"needle"}"#),
            (r#"{ "text" : "needle" }"#, 10, r#"{"text":"n"#),
        ] {
            let prefix = bounded_opaque_text(text, budget).unwrap();
            assert_eq!(prefix, expected, "budget={budget}, text={text:?}");
            assert!(prefix.len() <= budget);
        }
    }

    #[test]
    fn only_a_revision_conflict_requests_callback_index_retry() {
        for (outcome, expected) in [
            (Ok(0), IndexEnrichment::Applied),
            (Ok(1), IndexEnrichment::Applied),
            (Err("stale_index_observation"), IndexEnrichment::RevisionConflict),
            (Err("stale_index_observation_other"), IndexEnrichment::Unavailable),
            (Err("scope_busy"), IndexEnrichment::Unavailable),
            (Err("unauthorized"), IndexEnrichment::Unavailable),
            (Err(""), IndexEnrichment::Unavailable),
        ] {
            assert_eq!(index_enrichment_outcome(outcome), expected, "{outcome:?}");
        }
    }

    #[test]
    fn callback_revision_conflict_then_fresh_observation_indexes_the_answer() {
        use herder::application::completion::{Admission, CompletionCore, outbox_for_child};
        use herder::domain::completion::ChildCompletion;

        let mut f = Fixture::new();
        f.policy.harness = "codex".into();
        let address = f.own();
        let authority = f.index_v5();
        let who = identity("alice");
        let session = SessionRef("owned".into());
        let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
        let user = |text: &str| herder::search::messages::IndexedMessage {
            message_id: "turn:turn:user".into(),
            message_no: 0,
            role: "user".into(),
            text: text.into(),
            finished_at: None,
            timestamp_ms: None,
            is_final: false,
        };
        let write_user = |text: &str| {
            authority.observe_session_messages(
                &who,
                std::slice::from_ref(&grant),
                &session,
                &f.policy.instance,
                &[user(text)],
                true,
            )
        };
        write_user("initial user").unwrap();
        let before_native_read = observation_revision(&who, &f.policy, &session).unwrap();

        // A concurrent normal observation changes the compare token without
        // adding or confirming the completed assistant answer.
        write_user("latest user edit").unwrap();
        let after_user_edit = observation_revision(&who, &f.policy, &session).unwrap();
        assert_ne!(before_native_read, after_user_edit);
        let reads = Cell::new(0);
        let native_read = |user_text: &str, answer_text: &str| {
            reads.set(reads.get() + 1);
            json!({"turns":[{
                "id":"turn", "status":"completed", "completedAt":1700000000000_i64,
                "items":[
                    {"id":"user", "type":"userMessage",
                     "content":[{"type":"text", "text":user_text}]},
                    {"id":"answer", "type":"agentMessage", "phase":"final_answer",
                     "text":answer_text}
                ]
            }]})
        };
        let stale_thread = native_read("initial user", "stale callback body");
        assert_eq!(
            observe_codex_turns(&who, &f.policy, &session, &stale_thread, Some(&before_native_read)),
            IndexEnrichment::RevisionConflict,
        );
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let saved_user: String = db.query_row(
            "SELECT content FROM session_search_messages WHERE session_ref=?1 AND message_id='turn:turn:user'",
            [&key],
            |row| row.get(0),
        ).unwrap();
        let answers: i64 = db.query_row(
            "SELECT count(*) FROM session_search_messages WHERE session_ref=?1 AND role='assistant'",
            [&key],
            |row| row.get(0),
        ).unwrap();
        assert_eq!((saved_user.as_str(), answers), ("latest user edit", 0));
        assert_eq!(observation_revision(&who, &f.policy, &session).unwrap(), after_user_edit);
        let accept_terminal = |thread: &Value| {
            let mut turns = super::super::super::owner_callback_turns::terminal_turns(
                thread,
                &Default::default(),
            );
            assert_eq!(turns.len(), 1);
            let turn = turns.remove(0);
            let event = ChildCompletion {
                event_id: turn.turn_id,
                child: session.clone(),
                parent: Some(SessionRef("callback-parent:fixture".into())),
                confirmed: true,
                parent_stopped: false,
            };
            authority.callback_store(|writer| {
                CompletionCore::new(writer, || 0)
                    .accept_payload(&event, json!({"message":turn.last_assistant}))
            }).unwrap().unwrap()
        };
        assert_eq!(accept_terminal(&stale_thread), Admission::Accepted);

        // The retry captures again before a new read. Its different answer
        // proves this path does not reuse the rejected native snapshot.
        let fresh_revision = observation_revision(&who, &f.policy, &session).unwrap();
        let fresh_thread = native_read("latest user edit", "fresh callback needle");
        assert_eq!(
            observe_codex_turns(&who, &f.policy, &session, &fresh_thread, Some(&fresh_revision)),
            IndexEnrichment::Applied,
        );
        assert_eq!(reads.get(), 2);
        let saved_answer: (String, bool, Option<String>) = db.query_row(
            "SELECT content,is_final,finished_at FROM session_search_messages \
             WHERE session_ref=?1 AND message_id='turn:turn:answer'",
            [&key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(saved_answer.0, "fresh callback needle");
        assert!(saved_answer.1);
        assert!(saved_answer.2.is_some());
        let last = payload(indexed_call(
            &who,
            &catalog::Request::Session(catalog::Session::LastAssistant {
                session_ref: session.0.clone(),
            }),
            &f.policy,
            &f.policy.instance,
        ).unwrap());
        assert_eq!(last["text"], "fresh callback needle");
        assert_eq!(accept_terminal(&fresh_thread), Admission::Duplicate);
        let outbox = outbox_for_child(&db, &session.0).unwrap();
        assert_eq!(outbox.len(), 1);
        assert_eq!(outbox[0]["attempts"], 0);
        assert_eq!(outbox[0]["state"], "queued");

        let events = |thread: &Value| {
            super::super::super::owner_callback_turns::terminal_turns(thread, &Default::default())
                .into_iter()
                .map(|event| (event.turn_id, event.enrolled_turn, event.status))
                .collect::<Vec<_>>()
        };
        assert_eq!(events(&stale_thread), [("turn".into(), "turn".into(), "completed".into())]);
        assert_eq!(events(&fresh_thread), events(&stale_thread));
    }

    #[test]
    fn oversized_native_record_keeps_opaque_prefix_without_normalized_rows() {
        for version in [4, 5] {
            let f = Fixture::new();
            let address = f.own();
            let authority = if version == 5 { Some(f.index_v5()) } else { f.index(&[]); None };
            let who = identity("alice");
            let session = SessionRef("owned".into());
            let source = json!({"id":"large","role":"user",
                "text":format!("needle {}", "界".repeat(SEARCH_TEXT_LIMIT / 3 + 10))}).to_string();
            assert!(source.len() > SEARCH_TEXT_LIMIT);
            if version == 4 {
                let digest: String = Sha256::digest(source.as_bytes()).iter()
                    .map(|byte| format!("{byte:02x}")).collect();
                let old_id = format!("ahap-raw-sha256:{digest}");
                let old = ScopedAuthority::new(f.policy.db.clone(), f.policy.gate.clone(),
                    f.policy.generation.clone()).unwrap();
                let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
                old.index_transcript_snapshot(&who, &[grant], &session, &f.policy.instance,
                    &old_id, "", true).unwrap();
            }
            let expected = observation_revision(&who, &f.policy, &session).unwrap();
            assert!(ingest(&who, &f.policy, &f.policy.instance, &session,
                &raw_text(&source, true), Some(&expected)).unwrap());
            let db = Connection::open(&f.policy.db).unwrap();
            let key = index::canonical_session_ref(&address).unwrap();
            let matches: i64 = db.query_row(
                "SELECT count(*) FROM session_search_fts WHERE session_search_fts MATCH 'needle' AND session_ref=?1",
                [&key], |row| row.get(0),
            ).unwrap();
            assert_eq!(matches, 1, "v{version} must preserve the searchable opaque prefix");
            let content: String = db.query_row(
                "SELECT content FROM session_search_fts WHERE session_ref=?1", [&key], |row| row.get(0),
            ).unwrap();
            assert!(content.len() <= SEARCH_TEXT_LIMIT && content.contains("needle"));
            if let Some(authority) = authority {
                let normalized: i64 = db.query_row(
                    "SELECT count(*) FROM session_search_messages WHERE session_ref=?1 AND message_no>0",
                    [&key], |row| row.get(0),
                ).unwrap();
                assert_eq!(normalized, 0, "a cut record is never a normalized message");
                let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
                authority.observe_transcript(&who, &[grant], &session, &f.policy.instance, b"[]", true).unwrap();
                let expected = observation_revision(&who, &f.policy, &session).unwrap();
                assert_eq!(ingest(&who, &f.policy, &f.policy.instance, &session,
                    &raw_text(&source, true), Some(&expected)), Err("normalized_index_preserved"));
            }
        }
    }

    #[test]
    fn search_budget_keeps_whole_native_records() {
        let rows = json!([
            {"id":"first","role":"user","text":"old"},
            {"id":"second","role":"user","text":"new needle"},
            {"id":"large","role":"user","text":"x".repeat(600)},
        ]);
        let first = rows[0].to_string();
        let second = rows[1].to_string();
        let budget = first.len() + second.len() + 1;
        for source in [
            rows.to_string(),
            json!({"messages":rows}).to_string(),
            json!({"data":rows,"cursor":{"next":null}}).to_string(),
            format!("{}\n{}", json!({"data":[rows[0].clone()]}), json!({"data":[rows[1].clone(),rows[2].clone()]})),
        ] {
            let (content, truncated) = bounded_search_text(&source, budget).unwrap();
            assert!(truncated);
            assert!(content.len() <= budget);
            let observed = herder::search::observation::transcript_observation_with_truncation(content.as_bytes(), true);
            assert!(observed.recognized, "{content}");
            assert_eq!(observed.messages.iter().map(|row| row.message.message_id.as_str()).collect::<Vec<_>>(), ["first", "second"]);
        }
        for (source, budget, expected, truncated) in [
            ("plain", 5, "plain", false),
            ("éé", 3, "é", true),
            ("abc", 0, "", true),
        ] {
            assert_eq!(bounded_search_text(source, budget).unwrap(), (expected.into(), truncated));
        }
        let malformed = format!("{{\"data\":[{},{}", rows[0], rows[2]);
        let (content, _) = bounded_search_text(&malformed, budget).unwrap();
        assert!(!herder::search::observation::transcript_observation_with_truncation(content.as_bytes(), true).recognized);
    }

    #[test]
    fn bounded_opencode_export_indexes_early_new_messages_without_replacing_saved_rows() {
        let f = Fixture::new();
        let address = f.own();
        let authority = f.index_v5();
        let who = identity("alice");
        let session = SessionRef("owned".into());
        let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
        authority.observe_transcript(&who, std::slice::from_ref(&grant), &session, &f.policy.instance,
            br#"[{"id":"old","role":"user","text":"saved"}]"#, true).unwrap();
        let source = json!({"data":[
            {"id":"old","role":"user","text":"saved"},
            {"id":"new","role":"user","text":"earlyneedle"},
            {"id":"large","role":"user","text":"x".repeat(SEARCH_TEXT_LIMIT)},
        ],"cursor":{"next":null}}).to_string();
        let before = observation_revision(&who, &f.policy, &session).unwrap();
        assert!(ingest(&who, &f.policy, &f.policy.instance, &session, &raw_text(&source, true), Some(&before)).unwrap());
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let saved: Vec<(String, String)> = db.prepare(
            "SELECT message_id,content FROM session_search_messages WHERE session_ref=?1 AND message_no>0 ORDER BY message_no",
        ).unwrap().query_map([&key], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(saved, [("old".into(), "saved".into()), ("new".into(), "earlyneedle".into())]);
        let partial: bool = db.query_row("SELECT content_truncated FROM session_search_state WHERE session_ref=?1", [&key], |row| row.get(0)).unwrap();
        assert!(partial);
    }

    #[test]
    fn stale_callback_turn_preserves_confirmed_finality_and_native_events() {
        let mut f = Fixture::new();
        f.policy.harness = "codex".into();
        let address = f.own();
        let authority = f.index_v5();
        let who = identity("alice");
        let session = SessionRef("owned".into());
        let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
        let before_native_read = observation_revision(&who, &f.policy, &session).unwrap();
        let completed = json!({"turns":[{"id":"turn","status":"completed","completedAt":1700000000000_i64,
            "items":[{"id":"answer","type":"agentMessage","phase":"final_answer","text":"confirmed"}]}]});
        authority.enrich_session_messages(&who, &[grant], &session, &f.policy.instance,
            &herder::search::observation::codex_turns(&completed)).unwrap();
        let stale = json!({"turns":[{"id":"turn","status":"inProgress",
            "items":[{"id":"answer","type":"agentMessage","phase":"final_answer","text":"confirmed"}]}]});
        observe_codex_turns(&who, &f.policy, &session, &stale, Some(&before_native_read));
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let saved: (bool, Option<String>) = db.query_row(
            "SELECT is_final,finished_at FROM session_search_messages WHERE session_ref=?1 AND message_id='turn:turn:answer'",
            [key], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert!(saved.0);
        assert!(saved.1.is_some());
        let events = super::super::super::owner_callback_turns::terminal_turns(&completed, &Default::default());
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, "completed");
    }
