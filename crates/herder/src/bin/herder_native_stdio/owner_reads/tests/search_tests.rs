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
                |_, _| Ok((b"unrelated".to_vec(), "text")),
                |address, _| {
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
    fn bulk_search_reports_only_registered_metadata_and_marks_missing_rows_partial() {
        let f = Fixture::new();
        f.own();
        let cached = f.create("alice", "older", &f.policy.instance, "native-older");
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        f.index(&[(cached, "NeedleTitle from indexed history")]);
        let inventory_calls = std::cell::Cell::new(0);
        let result = payload(
            native_search_with_inventory(
                &identity("alice"),
                &search("NeedleTitle"),
                &f.policy,
                &f.root,
                |_, _| Err(ReadError("transcript temporarily unavailable".into())),
                |ids, _| {
                    assert_eq!(ids.iter().map(String::as_str).collect::<Vec<_>>(), ["native-older", "native-owned"]);
                    inventory_calls.set(inventory_calls.get() + 1);
                    Ok((vec![
                        json!({"id":"native-owned", "title":"NeedleTitle"}),
                        json!({"id":"native-foreign", "title":"NeedleTitle"}),
                    ], false))
                },
            )
            .unwrap(),
        );
        assert_eq!(inventory_calls.get(), 1);
        assert_eq!(result["total_hits"], 2, "{result}");
        assert_eq!(result["hits"][0]["session_ref"], "older", "{result}");
        assert_eq!(result["hits"][1]["session_ref"], "owned", "{result}");
        assert_eq!(result["complete"], false);
        assert!(result["limitations"].to_string().contains("no metadata observation"));
    }

    #[test]
    fn project_search_with_no_observed_matches_stays_partial_when_inventory_stops_early() {
        let f = Fixture::new();
        f.own();
        f.index(&[]);
        let request = catalog::Request::Search(catalog::Search::Search {
            query: "needle".into(),
            project_ref: Some("/path/known-only-to-native".into()),
            cursor: None,
        });
        let result = payload(native_search_with_inventory(
            &identity("alice"), &request, &f.policy, &f.root,
            |_, _| panic!("no session can be matched to the project without metadata"),
            |_, _| Ok((vec![], false)),
        ).unwrap());
        assert_eq!(result["hits"], json!([]), "{result}");
        assert_eq!(result["authorized_sessions"], 0, "{result}");
        assert_eq!(result["complete"], false, "{result}");
        assert!(result["limitations"].to_string().contains("no metadata observation"), "{result}");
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

    #[test]
    fn semantic_growth_uses_the_current_lexical_authority_after_fake_vector_search() {
        use crate::local_owner::owner_rag::{Stages, current_text};
        use herder::{mcp::catalog::{IndexedSearch, SearchMode}, rag};
        let f = Fixture::new();
        f.own();
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        f.index(&[]);
        let old = r#"{"messages":[{"text":"First observation."}]}"#;
        let new_text = "A newly appended synthetic message uniquely searchable.";
        let grown = json!({"messages":[{"text":"First observation."},{"text":new_text}]}).to_string();
        let refresh = |snapshot: &str| {
            payload(f.invoke(search("First"), |method, params| {
                if method == "listSessions" {
                    return Ok(json!([{"id":"native-owned"},{"id":"unregistered-hidden"},{"id":"native-foreign"}]));
                }
                assert_eq!(method, "getRawTranscript");
                assert_eq!(params["id"], "native-owned");
                Ok(raw_text(snapshot, true))
            }))
        };
        assert_eq!(refresh(old)["refresh"]["indexed"], 1);
        let owner = rag::scope::owner_scope(&f.policy.principal.0, &f.policy.instance,
            &f.policy.generation, &f.policy.harness);
        let settings = json!({"options":{"enabled":true,"harnesses":{"opencode":true}},
            "qwen_activation":{"collection":rag::COLLECTION,"model":rag::MODEL,
                "dimensions":rag::DIMENSIONS,"verified":true}});
        let input: IndexedSearch = serde_json::from_value(json!({
            "query":"recent unique addition", "mode":"semantic"
        })).unwrap();
        assert!(!new_text.contains(&input.query));
        // The fake embedding maps the synonymous query to a matching point.
        // The fake vector server deliberately ignores its filter and returns
        // extra duplicate/foreign/hidden points; the real reducer must reject them.
        let fake = |query: &str, filter: Vec<Value>, _: usize| {
            assert_eq!(query, "recent unique addition");
            assert!(filter.contains(&json!({"key":"owner_scope","match":{"value":owner}})));
            assert!(filter.contains(&json!({"key":"session_id","match":{"any":["native-owned"]}})));
            let hit = |id: &str, scope: &str, text: &str| rag::Hit { score: 0.99, payload: json!({
                "owner_scope":scope, "harness":"opencode", "session_id":id,
                "embedding_model":rag::MODEL, "embedding_dimensions":rag::DIMENSIONS,
                "project":"/synthetic/project", "text":text
            }) };
            Ok(vec![hit("native-owned", "foreign-scope", "foreign secret"),
                hit("native-foreign", &owner, "foreign secret"),
                hit("unregistered-hidden", &owner, "hidden secret"),
                hit("native-owned", &owner, new_text), hit("native-owned", &owner, new_text)])
        };
        let lexical = || registered_corpus_with_limit(&identity("alice"), &f.policy,
            &f.policy.instance, REGISTRY_LIMIT, None).unwrap();
        assert_eq!(lexical().sessions.iter().map(|(_,address)|address.native_session_id.as_str()).collect::<Vec<_>>(), ["native-owned"]);
        let scope_owner=rag::scope::SemanticOwner{profile:f.policy.semantic_profile.as_deref(),
            principal:&f.policy.principal.0,generation:&f.policy.generation,harness:&f.policy.harness,
            db:&f.policy.db,gate:&f.policy.gate};
        let collect = |stages: Stages, allow_project: bool| {
            let db = read_store(&f.policy).unwrap();
            let (visible, _) = rag::scope::registered_visible(&db, &f.policy.principal.0,
                &f.policy.instance, &f.policy.generation, &f.policy.harness, REGISTRY_LIMIT).unwrap();
            assert_eq!(visible,lexical().sessions);
            let bindings = visible.iter().map(|(session,address)|
                (address.native_session_id.as_str(),session.0.as_str())).collect();
            let mut output = json!({"hits":[]});
            let options = if allow_project { json!({}) } else { json!({"excludedFolders":["/synthetic"]}) };
            stages.combine(&mut output, bindings, "opencode", 0, 0, |id, row| {
                visible.iter().find(|(_,address)| address.native_session_id == id)
                    .is_some_and(|(session,address)| row["project"].as_str().is_some_and(|project|
                        rag::scope::semantic_project_allowed(&db, session, address, &scope_owner, project, &options))
                        && current_text(&db, address, row))
            });
            output
        };
        let query = || {
            let corpus=lexical();
            let ids=corpus.sessions.iter().map(|(_,address)|address.native_session_id.as_str()).collect();
            Stages::fetch_with(&input,&owner,"opencode",ids,None,5,&settings,fake).unwrap()
        };
        assert_eq!(collect(query(), true)["results"], json!([]), "unobserved vector text is not authoritative");
        assert_eq!(refresh(&grown)["refresh"]["indexed"], 1);
        for _ in 0..2 {
            let output = collect(query(), true);
            assert_eq!(output["results"].as_array().unwrap().len(), 1);
            assert_eq!(output["results"][0]["session_ref"], "owned");
            assert_eq!(output["results"][0]["text"], new_text);
            assert!(!output.to_string().contains("foreign secret"));
            assert!(!output.to_string().contains("hidden secret"));
        }
        assert_eq!(collect(query(), false)["results"], json!([]), "current exclusion rejects a stale point");
        let inflight = query();
        // Same protected fixture mutation as existing revocation-during-refresh test.
        {
            let m = fs::metadata(&f.policy.gate).unwrap();
            let _guard = acquire_pinned(&f.policy.gate, m.dev(), m.ino()).unwrap();
            let db = Connection::open(&f.policy.db).unwrap();
            db.create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8, |_| Ok(4)).unwrap();
            assert_eq!(db.execute("DELETE FROM intents WHERE intent_id='owned'", []).unwrap(), 1);
        }
        assert_eq!(collect(inflight, true)["results"], json!([]));
    }

#[test]
fn registered_search_finds_position_2049_but_not_foreign_or_unproved_matches() {
    let f = Fixture::new();
    let instance = &f.policy.instance;
    let old = f.create("alice", "old", instance, "z-old");
    let foreign = f.create("bob", "foreign", instance, "a-foreign");
    let unproved = SessionAddress {
        instance: instance.clone(),
        native_session_id: "a-0001".into(),
    };
    {
        let metadata = fs::metadata(&f.policy.gate).unwrap();
        let _gate = acquire_pinned(&f.policy.gate, metadata.dev(), metadata.ino()).unwrap();
        let mut db = Connection::open(&f.policy.db).unwrap();
        db.create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8, |_| Ok(3))
            .unwrap();
        let tx = db.transaction().unwrap();
        // These are correctly sealed bindings but have no member receipt.
        // Old is the 2049th candidate by both recency and immutable key.
        tx.execute(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<?1)
             INSERT INTO session_bindings SELECT printf('a-%04d',i),?2,?3,printf('a-%04d',i) FROM n",
            params![REGISTRY_LIMIT as i64, instance.node.0, instance.instance_id],
        ).unwrap();
        tx.execute_batch(
            "INSERT INTO lineage
                SELECT session_ref,'alice',NULL,NULL,'now' FROM session_bindings WHERE session_ref LIKE 'a-%';
             INSERT INTO humanstop_scopes
                SELECT session_ref,'global' FROM session_bindings WHERE session_ref LIKE 'a-%';
             INSERT INTO humanstop_scopes
                SELECT session_ref,'session:'||session_ref FROM session_bindings WHERE session_ref LIKE 'a-%';",
        ).unwrap();
        tx.execute(
            "INSERT INTO humanstop_sessions
             SELECT session_ref,?1,'fixture:'||session_ref,'now'
             FROM session_bindings WHERE session_ref LIKE 'a-%'",
            [&f.policy.generation],
        ).unwrap();
        tx.commit().unwrap();
    }
    f.index(&[
        (old, "zirconneedle permitted"),
        (foreign, "zirconneedle foreign"),
        (unproved, "zirconneedle unproved"),
    ]);

    let run = |load_registry| {
        let started = std::time::Instant::now();
        let reply = payload(handle_read::handle_with_registry(
            &identity("alice"),
            None,
            &search("zirconneedle"),
            &f.policy,
            instance,
            &f.root,
            &|method, params: Value| -> Result<Value, ReadError> {
                assert_eq!(method, "getRawTranscript");
                assert_eq!(params["id"], "z-old");
                Err(ReadError("use cached index in this fixture".into()))
            },
            &|corpus| {
                let rows = corpus.sessions.iter().map(|(_, address)| {
                    assert_eq!(address.native_session_id, "z-old");
                    ("z-old".to_owned(), json!({"id":"z-old"}))
                }).collect();
                Ok(SearchMetadata { rows, complete: true })
            },
            load_registry,
        ).unwrap());
        (reply, started.elapsed())
    };
    let (previous, before) = run(|identity, policy, instance| {
        registered_corpus_with_limit(identity, policy, instance, REGISTRY_LIMIT, None)
    });
    let (result, after) = run(search_registry::search_corpus);
    assert_eq!(previous["registry_truncated"], true, "{previous}");
    assert_eq!(previous["coverage"], "partial", "{previous}");
    assert_eq!(previous["total_hits"], 0, "{previous}");
    assert_eq!(result["registry_truncated"], false, "{result}");
    assert_eq!(result["authorized_sessions"], 1, "{result}");
    assert_eq!(result["total_hits"], 1, "{result}");
    assert_eq!(result["hits"][0]["session_ref"], "old", "{result}");
    assert!(result["hits"][0]["excerpt"].as_str().unwrap().contains("zirconneedle"));
    assert!(!result.to_string().contains("foreign"));
    assert!(!result.to_string().contains("unproved"));

    // Default hosted CI captures the print macros even for a passing test.
    use std::io::Write as _;
    writeln!(
        std::io::stderr().lock(),
        "full fixture search: before={before:?}; after={after:?}"
    )
    .expect("record the registry-search fixture timings");
}
