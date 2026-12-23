use super::*;

    #[tokio::test]
    async fn stale_workflow_turn_preserves_a_newer_completed_observation() {
        struct RacingTurnReader {
            authority: ScopedAuthority,
            identity: ConnectionIdentity,
            grants: Vec<Grant>,
            session: SessionRef,
            instance: InstanceRef,
        }
        impl ScopedMessageReader for RacingTurnReader {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                panic!("the workflow turn is already available")
            }
            fn read_workflow_turn(
                &mut self,
                _: &SessionAddress,
                expected: Option<&str>,
            ) -> Result<Option<Value>, crate::workflows::WorkflowReadError> {
                assert_eq!(expected, Some("turn"));
                let mut completed = json!({"turns":[{"id":"turn","status":"completed",
                    "completedAt":1700000000000_i64,"items":[{"id":"answer",
                    "type":"agentMessage","phase":"final_answer","text":"confirmed answer"}]}]});
                self.authority.enrich_session_messages(
                    &self.identity, &self.grants, &self.session, &self.instance,
                    &observation::codex_turns(&completed),
                ).unwrap();
                completed["turns"][0]["status"] = json!("inProgress");
                completed["turns"][0].as_object_mut().unwrap().remove("completedAt");
                Ok(Some(completed))
            }
        }
        let fixture = Fixture::new();
        let app = ScopedReadApplication::new(
            fixture.authority.clone(), fixture.instance.clone(), fixture.grants.clone(),
            RacingTurnReader {
                authority: fixture.authority.clone(), identity: fixture.identity.clone(),
                grants: fixture.grants.clone(), session: fixture.session.clone(),
                instance: fixture.instance.clone(),
            },
        );
        let result = app.call(&fixture.identity, catalog::Request::Session(
            catalog::Session::Messages {
                session_ref: fixture.session.0.clone(),
                cursor: Some(format!("{}:turn", crate::workflows::WORKFLOW_TURN_CURSOR)),
            },
        )).await.unwrap();
        assert_ne!(result.is_error, Some(true));
        assert_eq!(payload(result)["workflow_turn"], "turn");
        let answer = payload(fixture.authority.indexed_session_call(
            &fixture.identity, &fixture.grants, &fixture.instance, &fixture.last(),
        ).unwrap());
        assert_eq!(answer["text"], "confirmed answer");
        assert!(!answer["finished_at"].is_null());
    }

    #[tokio::test]
    async fn stale_native_page_is_returned_without_erasing_a_newer_index_commit() {
        struct RacingReader {
            authority: ScopedAuthority,
            identity: ConnectionIdentity,
            grants: Vec<Grant>,
            session: SessionRef,
            instance: InstanceRef,
        }
        impl ScopedMessageReader for RacingReader {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                self.authority.observe_transcript(&self.identity, &self.grants, &self.session, &self.instance,
                    br#"[{"id":"a","role":"user","text":"first"},{"id":"b","role":"user","text":"needle new"}]"#, true).unwrap();
                Ok(
                    json!({"messages":[{"id":"a","role":"user","text":"first"}],"next_cursor":null,"complete":true}),
                )
            }
        }
        let fixture = Fixture::new();
        let reader = RacingReader {
            authority: fixture.authority.clone(),
            identity: fixture.identity.clone(),
            grants: fixture.grants.clone(),
            session: fixture.session.clone(),
            instance: fixture.instance.clone(),
        };
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            reader,
        );
        let page = payload(
            app.call(
                &fixture.identity,
                catalog::Request::Session(catalog::Session::Messages {
                    session_ref: fixture.session.0.clone(),
                    cursor: None,
                }),
            )
            .await
            .unwrap(),
        );
        assert_eq!(page["page"]["messages"].as_array().unwrap().len(), 1);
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
        assert_eq!(result["matches"].as_array().unwrap().len(), 1);
        assert_eq!(result["matches"][0]["message_no"], 2);
    }

    #[tokio::test]
    async fn native_fallback_and_continuation_observe_partial_messages() {
        struct PagingReader;
        impl ScopedMessageReader for PagingReader {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                Ok(
                    json!({"messages":[{"id":"a","role":"user","text":"needle first"}],"next_cursor":"next","complete":false}),
                )
            }
            fn supports_native_pagination(&self) -> bool {
                true
            }
            fn read_message_snapshot(
                &mut self,
                _: &SessionAddress,
            ) -> Result<Option<Vec<Value>>, ()> {
                Err(())
            }
            fn read_native_page(
                &mut self,
                _: &SessionAddress,
                cursor: &str,
            ) -> Result<Option<Value>, ()> {
                assert_eq!(cursor, "next");
                Ok(Some(
                    json!({"messages":[{"id":"a","role":"user","text":"needle first"},{"id":"b","role":"user","text":"needle second"}],"next_cursor":null,"complete":true}),
                ))
            }
        }
        let fixture = Fixture::new();
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            PagingReader,
        );
        let request = |cursor| {
            catalog::Request::Session(catalog::Session::Messages {
                session_ref: fixture.session.0.clone(),
                cursor,
            })
        };
        let first = payload(app.call(&fixture.identity, request(None)).await.unwrap());
        let cursor = first["page"]["next_cursor"].as_str().unwrap().to_owned();
        let second = payload(
            app.call(&fixture.identity, request(Some(cursor)))
                .await
                .unwrap(),
        );
        assert_eq!(second["page"]["messages"].as_array().unwrap().len(), 2);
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
        assert_eq!(result["matches"].as_array().unwrap().len(), 2);
        assert_eq!(result["coverage"], "partial");
        assert_eq!(result["numbering"], "observed");
    }

    #[tokio::test]
    async fn indexed_mcp_reads_never_fetch_history_and_keep_acl_and_error_codes() {
        let fixture = Fixture::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let page = Arc::new(Mutex::new(
            json!({"messages":[],"next_cursor":null,"complete":false}),
        ));
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            Reader {
                page,
                calls: calls.clone(),
            },
        );
        let search = fixture.search(&fixture.session.0);
        assert_eq!(
            payload(app.call(&fixture.identity, search.clone()).await.unwrap())["code"],
            "index_empty"
        );
        assert_eq!(
            payload(
                app.call(&fixture.identity, fixture.search("missing"))
                    .await
                    .unwrap()
            )["code"],
            "session_unavailable"
        );
        let other = ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("bob".into()),
            }),
            None,
        );
        assert_eq!(
            payload(app.call(&other, search).await.unwrap())["code"],
            "session_unavailable"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn message_reads_incrementally_feed_search_and_last_without_changing_their_page() {
        let fixture = Fixture::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let first = json!({"messages":[
            {"id":"u","role":"user","text":"needle request"},
            {"id":"a","role":"assistant","text":"first final","phase":"stop","completed":1700000000000_i64},
            {"id":"p","role":"assistant","text":"intermediate","phase":"commentary"}
        ],"next_cursor":null,"complete":false});
        let page = Arc::new(Mutex::new(first.clone()));
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            Reader {
                page: page.clone(),
                calls: calls.clone(),
            },
        );
        let read = || {
            catalog::Request::Session(catalog::Session::Messages {
                session_ref: fixture.session.0.clone(),
                cursor: None,
            })
        };
        let observed = payload(app.call(&fixture.identity, read()).await.unwrap());
        assert_eq!(observed["page"], first);
        let searched = payload(
            app.call(&fixture.identity, fixture.search(&fixture.session.0))
                .await
                .unwrap(),
        );
        assert_eq!(searched["matches"][0]["message_no"], 1);
        assert_eq!(searched["coverage"], "partial");
        assert_eq!(
            payload(app.call(&fixture.identity, fixture.last()).await.unwrap())["text"],
            "first final"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        *page.lock().unwrap() = json!({"messages":[
            {"id":"a","role":"assistant","text":"first final"},
            {"id":"p","role":"assistant","text":"intermediate","phase":"commentary"},
            {"id":"z","role":"assistant","text":"second final","phase":"stop","completed":1700000100000_i64}
        ],"next_cursor":null,"complete":false});
        app.call(&fixture.identity, read()).await.unwrap();
        let answer = payload(app.call(&fixture.identity, fixture.last()).await.unwrap());
        assert_eq!(answer["message_no"], 4);
        assert_eq!(answer["text"], "second final");
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        let writer = fixture.authority.read_snapshot().unwrap();
        let count: i64 = writer
            .connection()
            .query_row(
                "SELECT count(*) FROM session_search_messages WHERE message_no>0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 4, "overlapping tails update existing native IDs");
    }

    #[tokio::test]
    async fn snapshot_pages_are_newest_first_like_native_pages() {
        struct SnapshotReader;
        impl ScopedMessageReader for SnapshotReader {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                Ok(json!({"messages":[{"id":"m249","role":"user","text":"newest"}],"next_cursor":"next","complete":false}))
            }
            fn supports_native_pagination(&self) -> bool {
                true
            }
            // The transcript is oldest first, as OpenCode returns it.
            fn read_message_snapshot(&mut self, _: &SessionAddress) -> Result<Option<Vec<Value>>, ()> {
                Ok(Some((0..250).map(|index| json!({"id":format!("m{index}"),"role":"user","text":"x","created":index})).collect()))
            }
        }
        let fixture = Fixture::new();
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            SnapshotReader,
        );
        let request = |cursor| {
            catalog::Request::Session(catalog::Session::Messages {
                session_ref: fixture.session.0.clone(),
                cursor,
            })
        };
        let first = payload(app.call(&fixture.identity, request(None)).await.unwrap());
        assert_eq!(first["page"]["messages"][0]["id"], "m249");
        assert_eq!(first["page"]["messages"].as_array().unwrap().len(), 100);
        let cursor = first["page"]["next_cursor"].as_str().unwrap().to_owned();
        let second = payload(app.call(&fixture.identity, request(Some(cursor))).await.unwrap());
        assert_eq!(second["page"]["messages"][0]["id"], "m149");
        let last_cursor = second["page"]["next_cursor"].as_str().unwrap().to_owned();
        let last = payload(app.call(&fixture.identity, request(Some(last_cursor))).await.unwrap());
        assert_eq!(last["page"]["messages"].as_array().unwrap().len(), 50);
        assert_eq!(last["page"]["messages"][49]["id"], "m0");
        assert!(last["page"]["next_cursor"].is_null());
    }
