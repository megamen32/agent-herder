use super::*;

#[test]
fn route_registration_uses_bound_title_without_copying_draft_identity() {
    let f = Fixture::new();
    f.own();
    let row = json!({"id":"draft", "title":"Bound title", "meta":{"routeId":"native-owned"}});
    let result = payload(f.invoke(sessions(), |_, _| Ok(json!([row]))));
    assert_eq!(result["sessions"][0]["id"], "native-owned");
    assert_eq!(result["sessions"][0]["title"], "Bound title");
}

#[test]
fn listing_uses_first_indexed_user_message_when_inventory_is_missing() {
    let f = Fixture::new();
    f.own();
    f.index_v5();
    let session = SessionRef("owned".into());
    let who = identity("alice");
    let revision = observation_revision(&who, &f.policy, &session).unwrap();
    let rows = herder::search::observation::message_observations(&[
        json!({"id":"a", "role":"assistant", "text":"Greeting"}),
        json!({"id":"u", "role":"user", "text":"Original question"}),
        json!({"id":"v", "role":"user", "text":"Follow-up"}),
    ]);
    observe_messages_at(&who, &f.policy, &session, &rows, true, &revision);
    let result = payload(f.invoke(sessions(), |_, _| Ok(json!([]))));
    assert_eq!(result["sessions"][0]["title"], "Original question", "{result}");
}

    #[test]
    fn qoder_complete_observation_removes_rows_missing_from_the_new_file() {
        use herder::application::scoped_stop::registration::{BoundedSessionProbe, RegistrationRequest};
        use herder::domain::adapter::{SessionActivity, SessionSnapshot};
        struct QoderProbe(InstanceRef);
        impl BoundedSessionProbe for QoderProbe {
            fn instance(&self) -> &InstanceRef { &self.0 }
            fn harness(&self) -> &str { "qoder" }
            fn probe_session(&self, native: &str) -> Result<SessionSnapshot, ()> {
                Ok(SessionSnapshot {
                    address: SessionAddress { instance: self.0.clone(), native_session_id: native.into() },
                    human_stop: false, activity: SessionActivity::Idle, capabilities: vec![],
                })
            }
        }
        let mut f = Fixture::new();
        f.policy.harness = "qoder".into();
        let authority = f.index_v5();
        let who = identity("alice");
        // Qoder membership requires its native-registration provenance. A
        // generic fresh-create receipt is intentionally not an owner grant.
        let registered = authority.register_existing(&who, &[Grant {
            principal: PrincipalId("alice".into()), action: Action::Write,
            resource: PrivateResource::Resource(format!("instance:{}", serde_json::to_string(&f.policy.instance).unwrap())),
        }], &QoderProbe(f.policy.instance.clone()), RegistrationRequest {
            native_session_id: "native-owned", workspace: None,
            request_key: "qoder-complete-observation", now: "now",
        }).expect("isolated Qoder native registration");
        let address = registered.address;
        let session = SessionRef(registered.session_ref);
        assert_eq!(f.policy.membership_source(&read_store(&f.policy).unwrap(), &session).unwrap(),
            Some("verified_native_registration"));
        for page in [
            json!({"messages":[{"id":"keep","role":"user","text":"kept"},{"id":"removed","role":"user","text":"gone"}],"partial":false,"next_cursor":null,"backwards_cursor":null}),
            json!({"messages":[{"id":"keep","role":"user","text":"kept"}],"partial":false,"next_cursor":null,"backwards_cursor":null}),
        ] {
            let expected = observation_revision(&who, &f.policy, &session).unwrap();
            let rows = herder::search::observation::message_observations(page["messages"].as_array().unwrap());
            let complete = super::super::super::owner_unavailable::message_page_complete(&f.policy.harness, &page);
            observe_messages_at(&who, &f.policy, &session, &rows, complete, &expected);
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
        let exported = payload(
            f.invoke(export("owned", catalog::ExportFormat::Native), |_, _| {
                Ok(raw_text("opaque new text", true))
            }),
        );
        assert_eq!(exported["indexing"]["status"], "not_indexed");
        assert_eq!(exported["indexing"]["code"], "normalized_index_preserved");
        let refreshed = payload(f.invoke(search("normalizedneedle"), |method, _| {
            if method == "listSessions" {
                Ok(json!([]))
            } else {
                Ok(raw_text("opaque new text", true))
            }
        }));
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
            assert!(revision.starts_with("messages:v2:complete:"), "{harness}");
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
