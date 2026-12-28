use super::*;

    #[test]
    fn native_search_reads_only_registered_metadata() {
        let f = Fixture::new();
        f.own();
        f.create("alice", "missing", &f.policy.instance, "native-missing");
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        f.index(&[]);
        let result = payload(
            native_search(
                &identity("alice"),
                &search("NeedleTitle"),
                &f.policy,
                &f.root,
                |_| Ok((b"unrelated".to_vec(), "text")),
                |address| {
                    if address.native_session_id == "native-missing" {
                        return Err(ReadError("session unavailable".into()));
                    }
                    assert_eq!(address.native_session_id, "native-owned");
                    Ok(json!({"id":"native-owned", "title":"NeedleTitle"}))
                },
            )
            .unwrap(),
        );
        assert_eq!(result["hits"][0]["session_ref"], "owned", "{result}");
        assert_eq!(result["complete"], false);
    }
    #[test]
    fn search_cursor_rejects_changed_snapshot() {
        let f = Fixture::new();
        let addresses: Vec<_> = (0..51)
            .map(|n| {
                f.create(
                    "alice",
                    &format!("session-{n}"),
                    &f.policy.instance,
                    &format!("native-{n}"),
                )
            })
            .collect();
        f.index(
            &addresses
                .iter()
                .cloned()
                .map(|a| (a, "needle"))
                .collect::<Vec<_>>(),
        );
        let native = |method: &str, _: Value| match method {
            "listSessions" => Ok(json!([])),
            "getRawTranscript" => Ok(raw_text("needle", true)),
            _ => panic!("unexpected native method {method}"),
        };
        let first = payload(f.invoke(search("needle"), native));
        let cursor = first["next_cursor"]
            .as_str()
            .expect("first page must carry a cursor");
        let second = catalog::Request::Search(catalog::Search::Search {
            query: "needle".into(),
            project_ref: None,
            cursor: Some(cursor.into()),
        });
        let second = payload(f.invoke(second, native));
        assert_eq!(second["hits"].as_array().unwrap().len(), 1, "{second}");
        assert_eq!(second["next_cursor"], Value::Null);
        f.create("alice", "new-session", &f.policy.instance, "new-native");
        let next = catalog::Request::Search(catalog::Search::Search {
            query: "needle".into(),
            project_ref: None,
            cursor: Some(cursor.into()),
        });
        let changed = payload(f.invoke(next, native));
        assert!(
            changed.get("code").is_some(),
            "changed snapshot must reject cursor: {changed}"
        );
    }
    #[test]
    fn slow_transcripts_do_not_hold_the_answer() {
        let f = Fixture::new();
        for n in 0..2 {
            f.create("alice", &format!("session-{n}"), &f.policy.instance, &format!("native-{n}"));
        }
        f.index(&[]);
        let read = std::cell::RefCell::new(vec![]);
        let ask = || {
            payload(f.invoke(search("needle"), |method, params| {
                if method == "listSessions" {
                    return Ok(json!([{"id":"native-1","title":"needle in a title"}]));
                }
                read.borrow_mut().push(params["id"].as_str().unwrap().to_owned());
                std::thread::sleep(REFRESH_TIME);
                Ok(raw_text("unrelated", true))
            }))
        };
        let result = ask();
        assert_eq!(read.borrow().len(), 1, "one slow account must not cost every slow read");
        assert_eq!(result["hits"][0]["session_ref"], "session-1", "{result}");
        assert_eq!(result["complete"], false, "{result}");
        ask();
        read.borrow_mut().sort();
        assert_eq!(*read.borrow(), ["native-0", "native-1"], "the next search takes the next one");
    }
    #[test]
    fn listing_cursor_rejects_changed_snapshot() {
        let f = Fixture::new();
        for n in 0..51 {
            f.create(
                "alice",
                &format!("session-{n}"),
                &f.policy.instance,
                &format!("native-{n}"),
            );
        }
        let native = |_: &str, _: Value| Ok(json!([]));
        let first = payload(f.invoke(sessions(), native));
        assert_eq!(first["sessions"].as_array().unwrap().len(), 50, "{first}");
        let cursor = first["next_cursor"].as_str().expect("listing cursor");
        let mut request = sessions();
        if let catalog::Request::Sessions(catalog::Sessions::List { cursor: value, .. }) =
            &mut request
        {
            *value = Some(cursor.into());
        }
        let second = payload(f.invoke(request.clone(), native));
        assert_eq!(second["sessions"].as_array().unwrap().len(), 1, "{second}");
        f.create("alice", "new-session", &f.policy.instance, "new-native");
        let changed = payload(f.invoke(request, native));
        assert!(changed.get("code").is_some(), "{changed}");
    }
    #[test]
    fn revoked_during_refresh_cannot_leak_cached_excerpt_or_count() {
        let f = Fixture::new();
        let own = f.own();
        f.index(&[(own, "revokedsecret cached private transcript")]);
        let result = payload(f.invoke(search("revokedsecret"), |method, params| {
            if method == "listSessions" {
                return Ok(json!([]));
            }
            assert_eq!(method, "getRawTranscript");
            assert_eq!(params["id"], "native-owned");
            // Revocation occurs while the native read is in flight. Acquiring
            // the fixture's real gate also proves no gate spans native I/O.
            let m = fs::metadata(&f.policy.gate).unwrap();
            let _guard = acquire_pinned(&f.policy.gate, m.dev(), m.ino()).unwrap();
            let db = Connection::open(&f.policy.db).unwrap();
            db.create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8,
                |_| Ok(4),
            )
            .unwrap();
            assert_eq!(
                db.execute("DELETE FROM intents WHERE intent_id='owned'", [])
                    .unwrap(),
                1
            );
            Ok(raw_text("revokedsecret fresh private transcript", true))
        }));
        assert_eq!(result["refresh"]["failures"][0]["code"], "unauthorized");
        assert_eq!(
            result["total_hits"], 0,
            "revoked cached counts must not leak: {result}"
        );
        assert_eq!(result["hits"], json!([]));
        assert_eq!(result["authorized_sessions"], 0);
        assert!(!result.to_string().contains("revokedsecret"));
        // The secret still exists in the derived cache; only snapshot-bound
        // authorization may decide whether FTS can expose it.
        let db = read_store(&f.policy).unwrap();
        assert_eq!(db.query_row("SELECT count(*) FROM session_search_fts WHERE session_search_fts MATCH 'revokedsecret'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }
    #[test]
    fn search_ingests_fresh_authorized_marker_without_preseeded_index() {
        let f = Fixture::new();
        f.own();
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        f.index(&[]);
        let calls = Cell::new(0);
        let result = payload(f.invoke(search("freshneedle"), |method, params| {
            if method == "listSessions" {
                return Ok(json!([{"id":"native-owned"}]));
            }
            calls.set(calls.get() + 1);
            assert_eq!(method, "getRawTranscript");
            assert_eq!(params["id"], "native-owned");
            Ok(raw_text(r#"{"messages":[{"text":"freshneedle"}]}"#, true))
        }));
        assert_eq!(calls.get(), 1);
        assert_eq!(result["total_hits"], 1);
        assert_eq!(result["hits"][0]["session_ref"], "owned");
        assert_eq!(result["coverage"], "complete");
        assert_eq!(result["refresh"]["indexed"], 1);
    }
    #[test]
    fn export_ingestion_survives_failed_refresh_and_preserves_truncation_in_store() {
        let f = Fixture::new();
        let own = f.own();
        f.index(&[]);
        let exported = payload(
            f.invoke(export("owned", catalog::ExportFormat::Native), |_, _| {
                Ok(raw_text("exportneedle", false))
            }),
        );
        assert_eq!(exported["complete"], false);
        assert_eq!(
            exported["indexing"],
            json!({"status":"indexed","content_truncated":true})
        );
        let db = read_store(&f.policy).unwrap();
        let (truncated,snapshot):(bool,String)=db.query_row("SELECT content_truncated,snapshot_id FROM session_search_state WHERE session_ref=?1",
            [serde_json::to_string(&own).unwrap()],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert!(truncated);
        assert!(snapshot.starts_with("ahap-raw-sha256:"));
        drop(db);
        let result = payload(f.invoke(search("exportneedle"), |method, _| {
            if method == "listSessions" {
                Ok(json!([]))
            } else {
                Err(ReadError("offline".into()))
            }
        }));
        assert_eq!(result["total_hits"], 1);
        assert_eq!(result["coverage"], "partial");
        assert_eq!(
            result["refresh"]["failures"][0]["code"],
            "source_unavailable"
        );
    }
    #[test]
    fn wrong_principal_and_instance_neither_fetch_nor_write_index() {
        let f = Fixture::new();
        f.own();
        f.index(&[]);
        let request = export("owned", catalog::ExportFormat::Native);
        let mut wrong = f.policy.instance.clone();
        wrong.instance_id = "other".into();
        for (who, instance) in [
            (identity("bob"), f.policy.instance.clone()),
            (identity("alice"), wrong.clone()),
        ] {
            assert_eq!(
                payload(
                    handle(&who, None, &request, &f.policy, &instance, &f.root, &never).unwrap()
                )["code"],
                "unauthorized"
            );
        }
        let revision = observation_revision(&identity("alice"), &f.policy, &SessionRef("owned".into())).unwrap();
        assert_eq!(
            ingest(
                &identity("bob"),
                &f.policy,
                &f.policy.instance,
                &SessionRef("owned".into()),
                &raw_text("secret", true),
                Some(&revision),
            ),
            Err("unauthorized")
        );
        assert_eq!(
            ingest(
                &identity("alice"),
                &f.policy,
                &wrong,
                &SessionRef("owned".into()),
                &raw_text("secret", true),
                Some(&revision),
            ),
            Err("unauthorized")
        );
        let db = read_store(&f.policy).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM session_search_state", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    #[test]
    fn snapshot_digest_is_stable_and_utf8_truncation_is_truthful() {
        let long = format!("{}é", "x".repeat(SEARCH_TEXT_LIMIT - 1));
        let a = search_snapshot(&raw_text(&long, true)).unwrap();
        assert!(a.truncated);
        assert_eq!(a.content.len(), SEARCH_TEXT_LIMIT - 1);
        assert_eq!(a.id, search_snapshot(&raw_text(&long, true)).unwrap().id);
        assert_ne!(
            a.id,
            search_snapshot(&raw_text("different", true)).unwrap().id
        );
        assert!(
            search_snapshot(&raw_text("observed", false))
                .unwrap()
                .truncated
        );
        assert_eq!(
            search_snapshot(&raw()).err(),
            Some("non_utf8_search_source")
        );
    }
    #[test]
    fn v3_is_not_migrated_by_read_or_export_and_errors_are_actionable() {
        let f = Fixture::new();
        f.own();
        let result = payload(f.invoke(search("marker"), never));
        assert_eq!(result["code"], "search_index_unavailable");
        for key in ["message", "expected", "correction"] {
            assert!(!result[key].as_str().unwrap().is_empty());
        }
        let exported = payload(
            f.invoke(export("owned", catalog::ExportFormat::Native), |_, _| {
                Ok(raw_text("marker", true))
            }),
        );
        assert_eq!(exported["bytes_base64"], STANDARD.encode("marker"));
        assert_eq!(exported["indexing"]["status"], "not_indexed");
        assert_eq!(
            read_store(&f.policy)
                .unwrap()
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
    }
    fn indexed(query: &str) -> catalog::Request {
        catalog::Request::Search(catalog::Search::Indexed(catalog::IndexedSearch {
            query: query.into(),
            project: None,
            harnesses: Some(vec!["chatgpt".into()]),
            from: None,
            to: None,
            limit: None,
            mode: catalog::SearchMode::Exact,
        }))
    }
    #[test]
    fn a_web_chat_is_found_in_the_index_and_its_page_is_not_read() {
        let mut f = Fixture::new();
        f.policy.harness = "chatgpt".into();
        let own = f.own();
        f.index(&[(own, "webneedle in a chat read before")]);
        let result = payload(f.invoke(indexed("webneedle"), never));
        assert_eq!(result["hits"][0]["session_ref"], "owned", "{result}");
        assert_eq!(result["coverage"], "partial", "{result}");
        assert_eq!(result["refresh"]["indexed"], 0);
        assert!(result.get("run").is_none(), "no process updates the run state: {result}");
    }
