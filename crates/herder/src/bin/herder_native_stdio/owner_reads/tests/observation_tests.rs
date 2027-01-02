use super::*;

    fn hermes_trace() -> (String, Value) {
        let trace = json!({
            "schema": "agent-herder.hermes-cli-trace.v1",
            "session_id": "native-owned", "native_session_id": "cli-session",
            "status": "running", "timeout_ms": 60000, "timed_out": false,
            "termination_reason": null,
            "execution": {"provider":"fixture", "reasoning":"high", "toolsets":"terminal"},
            "stdout": "Привет stdoutneedle\n", "stderr": "stderrneedle [REDACTED]\n"
        });
        let text = format!("{trace}\n");
        let mut raw = raw_text(&text, false);
        raw["source"] = json!({
            "kind":"observed-cli-output", "location":"hermes:cli:cli-session", "format":"json"
        });
        raw["limitations"] = json!(["Bounded CLI streams only; no native Hermes events."]);
        (text, raw)
    }

    #[test]
    fn hermes_cli_trace_v1_is_archived_and_searchable_as_opaque_output() {
        // Keep the fixture's authorized, refresh-capable profile. Hermes supplies
        // the wire format here; its MCP profile does not enable search refresh.
        let f = Fixture::new();
        let address = f.own();
        f.index_v5();
        check_trace(&f, "owned", &address, true);
    }

    #[test]
    fn registered_hermes_exports_cli_trace_and_searches_without_native_refresh() {
        let (f, session, address) = registered_fixture("hermes", "hermes-cli-trace");
        check_trace(&f, &session.0, &address, false);
    }

    fn check_trace(f: &Fixture, alias: &str, address: &SessionAddress, refresh: bool) {
        let (text, raw) = hermes_trace();
        let denied = payload(f.invoke(export("unregistered-cli", catalog::ExportFormat::Native), never));
        assert_eq!(denied["code"], "unauthorized");
        let called = std::cell::Cell::new(false);
        let exported = payload(f.invoke(
            export(alias, catalog::ExportFormat::Native),
            |method, params| {
                assert!(!called.replace(true));
                assert_eq!(method, "getRawTranscript");
                assert_eq!(params, json!({"id":"native-owned"}));
                Ok(raw.clone())
            },
        ));
        assert!(called.get(), "export skipped native callback: {exported}");
        let inline = STANDARD.decode(exported["bytes_base64"].as_str().expect("inline native export")).unwrap();
        assert_eq!(inline, text.as_bytes());
        let handle = &exported["handle"];
        assert_eq!(fs::read(handle["path"].as_str().unwrap()).unwrap(), inline);
        let manifest: Value = serde_json::from_slice(
            &fs::read(handle["manifestPath"].as_str().unwrap()).unwrap(),
        ).unwrap();
        assert_eq!(manifest["target"]["sessionId"], "native-owned");
        assert_eq!(manifest["target"]["harness"], f.policy.harness.as_str());
        for field in ["source", "complete", "timestampCoverage", "limitations"] {
            assert_eq!(exported[field], raw[field]);
            assert_eq!(manifest["target"][field], raw[field]);
        }
        assert_eq!(exported["digest"]["counts"]["messages"], 0);
        assert_eq!(exported["digest"]["recent"], json!([]));
        assert_eq!(exported["indexing"], json!({"status":"indexed","content_truncated":true}));
        for marker in ["stdoutneedle", "stderrneedle"] {
            let found = payload(f.invoke(search(marker), |method, _| match method {
                "listSessions" => Ok(json!([])),
                "getRawTranscript" if refresh => Err(ReadError("offline".into())),
                _ => panic!("unexpected search callback: {method}"),
            }));
            if refresh {
                assert_eq!(found["refresh"]["failures"][0]["code"], "source_unavailable");
            } else {
                assert_eq!(found["refresh"]["indexed"], 0, "{found}");
                assert_eq!(found["refresh"]["failures"], json!([]));
            }
            assert_eq!(found["coverage"], "partial");
            assert_eq!(found["total_hits"], 1);
            assert_eq!(found["hits"][0]["session_ref"], alias);
        }
        let db = read_store(&f.policy).unwrap();
        let roles: String = db.query_row(
            "SELECT group_concat(role) FROM session_search_messages WHERE session_ref=?1",
            [index::canonical_session_ref(address).unwrap()], |row| row.get(0),
        ).unwrap();
        assert_eq!(roles, "legacy");
    }

    fn registered_fixture(harness: &'static str, request_key: &str) -> (Fixture, SessionRef, SessionAddress) {
        use herder::application::scoped_stop::registration::{BoundedSessionProbe, RegistrationRequest};
        use herder::domain::adapter::{SessionActivity, SessionSnapshot};
        struct Probe(InstanceRef, &'static str);
        impl BoundedSessionProbe for Probe {
            fn instance(&self) -> &InstanceRef { &self.0 }
            fn harness(&self) -> &str { self.1 }
            fn probe_session(&self, native: &str) -> Result<SessionSnapshot, ()> {
                Ok(SessionSnapshot {
                    address: SessionAddress { instance: self.0.clone(), native_session_id: native.into() },
                    human_stop: false, activity: SessionActivity::Idle, capabilities: vec![],
                })
            }
        }
        let mut f = Fixture::new();
        f.policy.harness = harness.into();
        let authority = f.index_v5();
        let who = identity("alice");
        // These profiles require native-registration provenance. A
        // generic fresh-create receipt is intentionally not an owner grant.
        let registered = authority.register_existing(&who, &[Grant {
            principal: PrincipalId("alice".into()), action: Action::Write,
            resource: PrivateResource::Resource(format!("instance:{}", serde_json::to_string(&f.policy.instance).unwrap())),
        }], &Probe(f.policy.instance.clone(), harness), RegistrationRequest {
            native_session_id: "native-owned", workspace: None,
            request_key, now: "now", wait: std::time::Duration::ZERO }).expect("isolated native registration");
        let address = registered.address;
        let session = SessionRef(registered.session_ref);
        assert_eq!(f.policy.membership_source(&read_store(&f.policy).unwrap(), &session).unwrap(),
            Some("verified_native_registration"));
        (f, session, address)
    }

    #[test]
    fn owner_messages_preserve_opencode_history_completeness() {
        let (f, session, _) = registered_fixture("opencode", "opencode-complete-readback");
        for complete in [true, false] {
            let result = payload(f.invoke(catalog::Request::Session(catalog::Session::Messages {
                session_ref: session.0.clone(), cursor: None, last: None,
            }), |method, params| {
                assert_eq!(method, "getSessionMessagesPage");
                assert_eq!(params, json!({"id":"native-owned","limit":200}));
                Ok(json!({"sessionId":"native-owned","source":"native-db","complete":complete,
                    "messages":[{"id":"prompt","role":"user","text":"recover me"}]}))
            }));
            assert_eq!(result["page"]["complete"], complete, "{result}");
            assert_eq!(result["page"]["next_cursor"], Value::Null);
            assert_eq!(result["page"]["messages"][0]["id"], "prompt");
        }
    }

    #[test]
    fn complete_observation_removes_rows_missing_from_the_new_page() {
        let (f, session, address) = registered_fixture("qoder", "qoder-complete-observation");
        let who = identity("alice");
        for page in [
            json!({"messages":[{"id":"keep","role":"user","text":"kept"},{"id":"removed","role":"user","text":"gone"}],"partial":false,"next_cursor":null,"backwards_cursor":null}),
            json!({"messages":[{"id":"keep","role":"user","text":"kept"}],"partial":false,"next_cursor":null,"backwards_cursor":null}),
        ] {
            let expected = observation_revision(&who, &f.policy, &session).unwrap();
            let rows = herder::search::observation::message_observations(page["messages"].as_array().unwrap());
            observe_messages_at(&who, &f.policy, &session, &rows, true, &expected);
            assert_eq!(herder::search::observation::public_page(page.clone()), page);
            assert!(page.get("complete").is_none());
        }
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let ids: Vec<String> = db.prepare("SELECT message_id FROM session_search_messages WHERE session_ref=?1 AND message_no>0 ORDER BY message_no")
            .unwrap().query_map([&key], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(ids, ["keep"]);
        let partial: bool = db.query_row("SELECT content_truncated FROM session_search_state WHERE session_ref=?1", [&key], |row| row.get(0)).unwrap();
        assert!(!partial);
    }

    #[test]
    fn private_observation_envelope_preserves_completion_without_changing_public_messages() {
        let legacy = json!([{"id":"answer","role":"assistant","text":"done"}]);
        let envelope = json!({"messages":legacy,"index_observations":[{"id":"answer","metadata":{"phase":null,"completionStatus":"finished_successfully","endTurn":true}}]});
        let (public, rows) = native_messages_with_observation(envelope.clone(), true).unwrap();
        assert_eq!(public, legacy);
        assert!(rows[0].message.is_final);
        assert!(native_messages_with_observation(envelope.clone(), false).is_err());
        let (public, _) = native_messages_with_observation(legacy.clone(), true).unwrap();
        assert_eq!(public, legacy, "older adapters may ignore the opt-in flag");
        let mut mismatched = envelope.clone();
        mismatched["index_observations"][0]["id"] = json!("other");
        assert!(
            !native_messages_with_observation(mismatched, true)
                .unwrap()
                .1[0]
                .message
                .is_final
        );
        let mut duplicated = envelope;
        let duplicate = duplicated["index_observations"][0].clone();
        duplicated["index_observations"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        assert!(
            !native_messages_with_observation(duplicated, true)
                .unwrap()
                .1[0]
                .message
                .is_final
        );
    }

    #[test]
    fn owner_chatgpt_explicitly_requests_evidence_and_returns_a_legacy_message_page() {
        let mut f = Fixture::new();
        f.policy.harness = "chatgpt".into();
        let address = f.own();
        f.index_v5();
        let request = catalog::Request::Session(catalog::Session::Messages {
            session_ref: "owned".into(),
            cursor: None,
            last: None,
        });
        let result = payload(f.invoke(request, |method, params| {
            assert_eq!(method, "getSessionMessages");
            assert_eq!(params["includeIndexObservation"], true);
            Ok(json!({"messages":[{"id":"answer","role":"assistant","text":"done"}],"index_observations":[{"id":"answer","metadata":{"completionStatus":"finished_successfully","endTurn":true}}]}))
        }));
        assert_eq!(
            result["page"]["messages"],
            json!([{"id":"answer","role":"assistant","text":"done"}])
        );
        assert!(result["page"].get("index_observations").is_none());
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let saved: (String, bool) = db.query_row(
            "SELECT content,is_final FROM session_search_messages WHERE session_ref=?1 AND message_id='answer'",
            [key], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(saved, ("done".into(), true));
        let last = payload(indexed_call(
            &identity("alice"),
            &catalog::Request::Session(catalog::Session::LastAssistant { session_ref: "owned".into() }),
            &f.policy, &f.policy.instance,
        ).unwrap());
        assert_eq!(last["text"], "done");
        assert_eq!(last["message_no"], 1);
    }

    #[test]
    fn skipped_opaque_export_is_not_reported_or_counted_as_indexed() {
        let f = Fixture::new();
        let address = f.own();
        f.index(&[]);
        let authority = ScopedAuthority::new(
            f.policy.db.clone(),
            f.policy.gate.clone(),
            f.policy.generation.clone(),
        )
        .unwrap();
        {
            let (gate, writer) = authority.lock_bounded(std::time::Duration::ZERO).unwrap();
            writer.migrate_search_v5(&gate).unwrap();
        }
        {
            let (_gate, mut writer) = authority.lock_bounded(std::time::Duration::ZERO).unwrap();
            let key = index::canonical_session_ref(&address).unwrap();
            herder::search::messages::upsert_messages(
                writer.connection_mut(),
                &key,
                &[herder::search::messages::IndexedMessage {
                    message_id: "known".into(),
                    message_no: 1,
                    role: "user".into(),
                    text: "normalizedneedle".into(),
                    finished_at: None,
                    timestamp_ms: None,
                    is_final: false,
                }],
            )
            .unwrap();
        }
        let (_, trace) = hermes_trace();
        let exported = payload(f.invoke(
            export("owned", catalog::ExportFormat::Native), |_, _| Ok(trace.clone()),
        ));
        assert_eq!(exported["indexing"]["status"], "not_indexed");
        assert_eq!(exported["indexing"]["code"], "normalized_index_preserved");
        let refreshed = payload(f.invoke(search("normalizedneedle"), |method, _| {
            if method == "listSessions" {
                Ok(json!([]))
            } else {
                Ok(raw_text("opaque new text", true))
            }
        }));
        assert_eq!(refreshed["total_hits"], 1);
        assert_eq!(refreshed["hits"][0]["session_ref"], "owned");
        assert_eq!(refreshed["refresh"]["indexed"], 0);
        assert_eq!(
            refreshed["refresh"]["failures"][0]["code"],
            "normalized_index_preserved"
        );
    }

    #[test]
    fn export_captures_revision_before_native_read_and_preserves_a_newer_commit() {
        let f = Fixture::new();
        let address = f.own();
        f.index(&[]);
        let authority = ScopedAuthority::new(
            f.policy.db.clone(),
            f.policy.gate.clone(),
            f.policy.generation.clone(),
        )
        .unwrap();
        {
            let (gate, writer) = authority.lock_bounded(std::time::Duration::ZERO).unwrap();
            writer.migrate_search_v5(&gate).unwrap();
        }
        let who = identity("alice");
        let session = SessionRef("owned".into());
        let grant = session_read_grant(&who, &f.policy, &f.policy.instance, &session).unwrap();
        let exported = payload(f.invoke(export("owned", catalog::ExportFormat::Native), |method, _| {
            assert_eq!(method, "getRawTranscript");
            // A newer writer wins while the old complete export is being read.
            authority.observe_transcript(&who, std::slice::from_ref(&grant), &session, &f.policy.instance,
                br#"[{"id":"a","role":"user","text":"first"},{"id":"b","role":"user","text":"new tail"}]"#, true).unwrap();
            Ok(raw_text(r#"[{"id":"a","role":"user","text":"first"}]"#, true))
        }));
        assert_eq!(exported["indexing"]["status"], "not_indexed");
        assert_eq!(exported["indexing"]["code"], "index_write_unavailable");
        let db = Connection::open(&f.policy.db).unwrap();
        let key = index::canonical_session_ref(&address).unwrap();
        let saved: String = db.query_row("SELECT content FROM session_search_messages WHERE session_ref=?1 AND message_id='b'", [key], |row| row.get(0)).unwrap();
        assert_eq!(saved, "new tail");
    }

    #[test]
    fn stamped_owner_callbacks_keep_complete_idless_transcripts_and_reject_stale_replacement() {
        for harness in ["codex", "opencode"] {
            let mut f = Fixture::new();
            f.policy.harness = harness.into();
            let address = f.own();
            f.index(&[]);
            let authority = ScopedAuthority::new(
                f.policy.db.clone(),
                f.policy.gate.clone(),
                f.policy.generation.clone(),
            )
            .unwrap();
            {
                let (gate, writer) = authority.lock_bounded(std::time::Duration::ZERO).unwrap();
                writer.migrate_search_v5(&gate).unwrap();
            }
            let who = identity("alice");
            let session = SessionRef("owned".into());
            let first = observation_revision(&who, &f.policy, &session).unwrap();
            observe_transcript_at(
                &who,
                &f.policy,
                &session,
                br#"[{"role":"user","text":"first"}]"#,
                true,
                &first,
            );
            let before_native_read = observation_revision(&who, &f.policy, &session).unwrap();
            observe_transcript_at(
                &who,
                &f.policy,
                &session,
                br#"[{"role":"user","text":"first"},{"role":"assistant","text":"new tail"}]"#,
                true,
                &before_native_read,
            );
            // The old complete callback must not remove the newer idless tail.
            observe_transcript_at(
                &who,
                &f.policy,
                &session,
                br#"[{"role":"user","text":"first"}]"#,
                true,
                &before_native_read,
            );
            let key = index::canonical_session_ref(&address).unwrap();
            let db = Connection::open(&f.policy.db).unwrap();
            let count: i64 = db.query_row("SELECT count(*) FROM session_search_messages WHERE session_ref=?1 AND message_no>0", [&key], |row| row.get(0)).unwrap();
            assert_eq!(count, 2, "{harness}");
            let (revision, truncated): (String, bool) = db.query_row("SELECT snapshot_id,content_truncated FROM session_search_state WHERE session_ref=?1", [key], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
            assert!(revision.starts_with("messages:v3:complete:"), "{harness}");
            assert!(!truncated, "{harness}");
        }
    }


    #[test]
    fn context_accepts_protected_authority_directory_alias() {
        let mut f = Fixture::new();
        f.own();
        let alias = f.root.join("authority-alias");
        std::os::unix::fs::symlink(&f.root, &alias).unwrap();
        f.policy.db = alias.join("state.db");
        f.policy.gate = alias.join("gate");
        let request = catalog::Request::Session(catalog::Session::Context {
            session_ref: Some("owned".into()),
        });
        let result = payload(f.invoke(request, never));
        assert_eq!(result["session_ref"], "owned", "{result}");
    }

    #[test]
    fn explicit_last_requests_only_the_native_tail_and_preserves_indexed_older_rows() {
        let mut f = Fixture::new();
        f.policy.harness = "chatgpt".into();
        let address = f.own();
        f.index_v5();
        let rows = (1..=200).map(|n| json!({
            "id":format!("room~m{n:04}"),"role":"user","text":format!("fixture {n}"),
            "timestamp":format!("2026-12-20T10:{:02}:{:02}Z",n/60,n%60)
        })).collect::<Vec<_>>();
        let read = |last: Option<usize>| {
            let pages = Cell::new(0);
            let result = payload(f.invoke(catalog::Request::Session(catalog::Session::Messages {
                session_ref:"owned".into(), cursor:None, last,
            }), |method, params| {
                assert_eq!(method,"getSessionMessages");
                assert_eq!(params["includeIndexObservation"], true);
                let limit=params["limit"].as_u64().unwrap() as usize;
                let mut collected=Vec::new();
                for page in rows.rchunks(20).take(limit.div_ceil(20)) {
                    pages.set(pages.get()+1);
                    collected.splice(0..0,page.iter().cloned());
                }
                let suffix=collected.len().saturating_sub(limit);
                Ok(json!(&collected[suffix..]))
            }));
            (result,pages.get())
        };
        let (short,pages)=read(Some(20));
        assert_eq!(pages,1,"a bounded room read should request only one native page");
        assert_eq!(short["page"]["messages"],json!(&rows[180..]));
        assert_eq!(short["page"]["complete"],false);
        let (full,pages)=read(None);
        assert_eq!(pages,10);
        assert_eq!(full["page"]["messages"],json!(rows));
        assert_eq!(full["page"]["complete"],false);
        let (again,pages)=read(Some(20));
        assert_eq!(pages,1);
        assert_eq!(again["page"]["messages"],short["page"]["messages"]);
        let db=Connection::open(&f.policy.db).unwrap();
        let key=index::canonical_session_ref(&address).unwrap();
        let retained:i64=db.query_row(
            "SELECT COUNT(*) FROM session_search_messages WHERE session_ref=?1 AND message_no>0",
            [key],|row|row.get(0)
        ).unwrap();
        assert_eq!(retained,200,"a partial native tail cannot delete the older indexed rows");
    }

    #[test]
    fn unconfirmed_draft_history_is_not_an_error_or_a_complete_empty_history() {
        let mut f = Fixture::new();
        f.policy.harness = "chatgpt".into();
        f.create("alice", "draft-owned", &f.policy.instance, "chatgpt::draft%3A00000000-0000-4000-8000-000000000001");
        f.index_v5();
        let request = catalog::Request::Session(catalog::Session::Messages {
            session_ref: "draft-owned".into(), cursor: None, last: None,
        });
        let result = payload(f.invoke(request, |method, params| {
            assert_eq!(method, "getSessionMessages");
            assert_eq!(params["includeIndexObservation"], true);
            Ok(json!({"messages":[],"index_observations":[],"draft_history_unknown":true}))
        }));
        assert_eq!(result["page"]["messages"], json!([]));
        assert_eq!(result["page"]["complete"], false);
        assert_eq!(result["page"]["draft_history_unknown"], true);
        assert_eq!(result["page"]["limitations"], json!(["No messages are known for this chat. It is not known whether the first message was sent."]));
    }
