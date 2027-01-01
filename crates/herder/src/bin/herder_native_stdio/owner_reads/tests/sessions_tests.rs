use super::*;

#[test]
fn unavailable_native_list_keeps_only_authorized_registry_rows_and_typed_reason() {
    let mut f = Fixture::new();
    f.policy.harness = "chatgpt".into();
    f.own();
    f.create("bob", "foreign", &f.policy.instance, "native-foreign");
    let request = |project: Option<&str>, scope: Option<&str>, parent: Option<&str>| {
        catalog::Request::Sessions(catalog::Sessions::List {
            project_ref: project.map(str::to_owned), node_ref: None, instance_ref: None,
            cursor: None, scope: scope.map(str::to_owned), archived: None,
            parent: parent.map(str::to_owned), limit: None, status: None, panel_snapshot: false, main_session_recent: false, cost_days: None,
        })
    };
    let read = |request, failure| {
        let calls = Cell::new(0);
        let result = handle(&identity("alice"), None, &request, &f.policy,
            &f.policy.instance, &f.root, &|method, _| {
                assert_eq!(method, "listSessions");
                calls.set(calls.get() + 1);
                Err::<Value, ReadFailure>(failure)
            }).unwrap();
        assert_eq!(calls.get(), 1);
        result
    };
    let result = read(request(None, None, None), ReadFailure::QueueTimeout);
    assert_ne!(result.is_error, Some(true), "known authorized rows should survive a native timeout");
    let page = payload(result);
    let rows = page["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["session_ref"], "owned");
    assert_eq!(rows[0]["status"], "unknown");
    assert_eq!(rows[0]["source"], "registered");
    assert_eq!(page["complete"], false);
    assert_eq!(page["native_coverage_complete"], false);
    assert_eq!(page["native_list_error"]["stage"], "queue");
    assert_eq!(page["native_list_error"]["error"], "timeout");
    assert_eq!(page["native_list_error"]["retry_after_ms"], 250);
    let notice = page["limitations"].to_string().to_lowercase();
    assert!(notice.contains("native") && notice.contains("queue") && notice.contains("timeout"));
    for filtered in [request(Some("/repo"), None, None), request(None, Some("tree"), None),
        request(None, None, Some("parent"))] {
        let result = read(filtered, ReadFailure::QueueTimeout);
        assert_eq!(result.is_error, Some(true));
        let error = payload(result);
        assert_eq!(error["code"], "source_unavailable");
        assert_eq!(error["stage"], "queue");
        assert_eq!(error["error"], "timeout");
        assert!(error.get("sessions").is_none());
    }
    let result = read(request(None, None, None), ReadFailure::Identity);
    assert_eq!(result.is_error, Some(true));
    assert_eq!(payload(result)["error"], "identity_mismatch");
}

    #[test]
    fn sessions_list_parent_filter_selects_the_senders_children_only() {
        let f = Fixture::new();
        f.own();
        f.create("alice", "nested", &f.policy.instance, "native-nested");
        // The same durable shape `record_attribution` writes: a child created by
        // a sender identified by its native session ID.
        let attribution = |session: &str, sender: Option<&str>| {
            let scope = json!(["attribution", session]).to_string();
            let record = AttributionRecord {
                callback_disabled: false,
                created_by_session: sender.map(|native| DeliveryPeer {
                    host_id: "node".into(),
                    harness: "opencode".into(),
                    native_session_id: native.into(),
                }),
                parent_session: None,
                first_delivered_by_session: None,
                created_by_label: None,
            };
            let db = Connection::open(&f.policy.db).unwrap();
            db.create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8,
                |_| Ok(3),
            )
            .unwrap();
            db.execute(
                "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
                 VALUES(?1,'created_by',?2,1,'now')",
                params![scope, serde_json::to_string(&record).unwrap()],
            )
            .unwrap();
        };
        attribution("nested", Some("lead-native"));
        let request = |parent: Option<&str>| {
            catalog::Request::Sessions(catalog::Sessions::List {
                project_ref: None,
                node_ref: None,
                instance_ref: None,
                cursor: None,
                scope: None,
                archived: None,
                parent: parent.map(str::to_owned),
                limit: None,
                status: None, panel_snapshot: false, main_session_recent: false, cost_days: None,
            })
        };
        let native = |method: &str, _: Value| {
            assert_eq!(method, "listSessions");
            Ok(json!([
                {"id":"native-owned","cwd":"/repo"},
                {"id":"native-nested","cwd":"/repo/sub"}
            ]))
        };
        let all = payload(f.invoke(request(None), native));
        assert_eq!(all["sessions"].as_array().unwrap().len(), 2, "{all}");
        let children = payload(f.invoke(request(Some("lead-native")), native));
        let sessions = children["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1, "{children}");
        assert_eq!(sessions[0]["session_ref"], "nested");
        assert_eq!(children["complete"], true);
        let none = payload(f.invoke(request(Some("unknown-lead")), native));
        assert_eq!(none["sessions"].as_array().unwrap().len(), 0, "{none}");
        assert_eq!(none["complete"], true);
    }

    /// Live 25.12: a Dot registered by hand under its bare id stayed without a title, the account's list names it `chatgpt::dot_…`.
    #[test]
    fn a_session_registered_by_its_bare_id_shows_what_the_source_lists_under_the_full_one() {
        let f = Fixture::new();
        for (reference, native) in [("bare", "dot_a"), ("both", "b"), ("full", "chatgpt::c")] {
            f.create("alice", reference, &f.policy.instance, native);
        }
        let request = catalog::Request::Sessions(catalog::Sessions::List {
            project_ref: None, node_ref: None, instance_ref: None, cursor: None, scope: None,
            archived: None, parent: None, limit: None, status: None, panel_snapshot: false, main_session_recent: false, cost_days: None,
        });
        let listed = payload(f.invoke(request, |_: &str, _: Value| Ok(json!([
            {"id":"chatgpt::dot_a","title":"Dot"},
            {"id":"chatgpt::b","title":"other name"},
            {"id":"b","title":"own name"},
            {"id":"chatgpt::c","title":"chat"},
            {"id":"chatgpt::stranger","title":"not registered"}
        ]))));
        let titles: BTreeMap<_, _> = listed["sessions"].as_array().unwrap_or_else(|| panic!("{listed}")).iter()
            .map(|row| (row["session_ref"].as_str().unwrap(), row["title"].as_str())).collect();
        assert_eq!(titles, BTreeMap::from([("bare", Some("Dot")), ("both", Some("own name")), ("full", Some("chat"))]));
    }

    /// Listings keep titles short: 80 characters name a thread, the rest is cut (2026-12-27 wish).
    #[test]
    fn session_titles_are_capped_at_eighty_characters() {
        let f = Fixture::new();
        f.own();
        f.create("alice", "long", &f.policy.instance, "native-long");
        let request = catalog::Request::Sessions(catalog::Sessions::List {
            project_ref: None, node_ref: None, instance_ref: None, cursor: None, scope: None,
            archived: None, parent: None, limit: None, status: None, panel_snapshot: false, main_session_recent: false, cost_days: None,
        });
        let listed = payload(f.invoke(request, |_: &str, _: Value| Ok(json!([
            {"id":"native-owned","title":"short"},
            {"id":"native-long","title":"x".repeat(200)}
        ]))));
        let rows = listed["sessions"].as_array().unwrap_or_else(|| panic!("{listed}"));
        let long = rows.iter().find(|row| row["session_ref"] == "long").unwrap();
        let title = long["title"].as_str().unwrap();
        assert!(title.chars().count() <= 80, "{title}");
        assert!(title.ends_with('…'));
        let short = rows.iter().find(|row| row["session_ref"] == "owned").unwrap();
        assert_eq!(short["title"], "short");
    }

    #[test]
    fn bounded_corpus_keeps_the_newest_registrations() {
        // Production 20.12: 279 OpenCode bindings over a 256 bound, cut by
        // session_ref order, hid a just-registered running session.
        let f = Fixture::new();
        for (reference, native) in [("a-old", "native-a"), ("b-old", "native-b"), ("z-new", "native-new")] {
            f.create("alice", reference, &f.policy.instance, native);
        }
        let corpus =
            registered_corpus_with_limit(&identity("alice"), &f.policy, &f.policy.instance, 2, None)
                .unwrap();
        let refs: Vec<_> = corpus.sessions.iter().map(|(r, _)| r.0.as_str()).collect();
        assert!(corpus.truncated);
        assert_eq!(refs, ["z-new", "b-old"]);
    }

    #[test]
    fn mine_limits_native_observation_to_exact_granted_caller_candidates() {
        let f = Fixture::new();
        f.create("alice", "mine", &f.policy.instance, "native-mine");
        f.create("alice", "other", &f.policy.instance, "native-other");
        f.create(
            "alice",
            "unattributed",
            &f.policy.instance,
            "native-unattributed",
        );
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        let caller = DeliveryPeer {
            host_id: "node".into(),
            harness: "opencode".into(),
            native_session_id: "caller".into(),
        };
        let db = Connection::open(&f.policy.db).unwrap();
        db.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            |_| Ok(3),
        )
        .unwrap();
        for (reference, creator) in [
            ("mine", "caller"),
            ("other", "alternate"),
            ("foreign", "caller"),
        ] {
            let record = AttributionRecord {
                created_by_session: Some(DeliveryPeer {
                    native_session_id: creator.into(),
                    harness: "openchamber".into(),
                    ..caller.clone()
                }),
                ..Default::default()
            };
            db.execute(
                "INSERT INTO settings VALUES (?1,'created_by',?2,1,'now')",
                params![
                    json!(["attribution", reference]).to_string(),
                    serde_json::to_string(&record).unwrap()
                ],
            )
            .unwrap();
        }
        let rows = registered_listing(
            &identity("alice"),
            Some(&caller),
            &f.policy,
            &f.policy.instance,
            None,
            None,
            None,
            None,
            Some("mine"),
            None,
            REGISTRY_LIMIT,
            |corpus| {
                assert_eq!(corpus.sessions.len(), 1);
                let (reference, _) = &corpus.sessions[0];
                assert_eq!(reference.0, "mine");
                Ok(BTreeMap::new())
            },
        )
        .unwrap();
        assert_eq!(rows["sessions"][0]["session_ref"], "mine");

        let alternate = DeliveryPeer {
            native_session_id: "alternate".into(),
            ..caller.clone()
        };
        let capped = registered_listing(
            &identity("alice"),
            Some(&alternate),
            &f.policy,
            &f.policy.instance,
            None,
            None,
            None,
            None,
            Some("mine"),
            None,
            1,
            |corpus| {
                assert!(corpus.sessions.is_empty());
                Ok(BTreeMap::new())
            },
        )
        .unwrap();
        assert_eq!(capped["sessions"], json!([]));
        assert_eq!(capped["complete"], false);

        db.execute(
            "UPDATE settings SET value_json='{}invalid', revision=revision+1 WHERE scope=?1",
            [json!(["attribution", "other"]).to_string()],
        )
        .unwrap();
        let invalid = registered_listing(
            &identity("alice"),
            Some(&caller),
            &f.policy,
            &f.policy.instance,
            None,
            None,
            None,
            None,
            Some("mine"),
            None,
            REGISTRY_LIMIT,
            |_| Ok(BTreeMap::new()),
        );
        assert_eq!(invalid.unwrap_err(), "invalid_attribution_store");
    }

    #[test]
    #[ignore = "large registered corpus; run explicitly to compare against the owner read deadline"]
    fn large_scoped_listing_resolves_receipts_within_owner_read_deadline() {
        let mut f = Fixture::new();
        f.policy.harness = "codex".into();
        for i in 0..1_002 {
            let reference = format!("child-{i:04}");
            f.create(
                "alice",
                &reference,
                &f.policy.instance,
                &format!("native-{reference}"),
            );
        }
        f.create("bob", "foreign-child", &f.policy.instance, "foreign-native");
        let db = Connection::open(&f.policy.db).unwrap();
        db.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            |_| Ok(3),
        )
        .unwrap();
        let peer = |id: &str| DeliveryPeer {
            host_id: "node".into(),
            harness: "opencode".into(),
            native_session_id: id.into(),
        };
        for (reference, caller) in [
            ("child-0001", "parent-a"),
            ("child-1001", "parent-b"),
            ("foreign-child", "parent-a"),
        ] {
            let record = AttributionRecord {
                created_by_session: Some(peer(caller)),
                ..Default::default()
            };
            db.execute(
                "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
                 VALUES(?1,'created_by',?2,1,'now')",
                params![
                    json!(["attribution", reference]).to_string(),
                    serde_json::to_string(&record).unwrap()
                ],
            )
            .unwrap();
        }
        drop(db);

        let mut elapsed = Vec::new();
        for (caller, expected) in [("parent-a", "child-0001"), ("parent-b", "child-1001")] {
            let caller_id = identity("alice").with_caller_session(Some(peer(caller)));
            let start = std::time::Instant::now();
            let rows = registered_listing(
                &caller_id,
                caller_id.caller_session(),
                &f.policy,
                &f.policy.instance,
                None,
                None,
                None,
                None,
                Some("mine"),
                None,
                REGISTRY_LIMIT,
                |corpus| {
                    assert_eq!(corpus.sessions.len(), 1);
                    let (reference, _) = &corpus.sessions[0];
                    assert_eq!(reference.0, expected);
                    Ok(corpus
                        .sessions
                        .iter()
                        .map(|(_, address)| {
                            (
                                address.native_session_id.clone(),
                                json!({"id":address.native_session_id,"cwd":"/repo"}),
                            )
                        })
                        .collect::<BTreeMap<_, _>>())
                },
            )
            .unwrap();
            let duration = start.elapsed();
            println!("{caller}: {:.3}s", duration.as_secs_f64());
            elapsed.push(duration);
            let sessions = rows["sessions"].as_array().unwrap();
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0]["session_ref"], expected);
        }
        assert!(
            elapsed.iter().all(|d| d.as_secs() < 20),
            "exceeds owner read deadline: {elapsed:?}"
        );
    }
    #[test]
    fn context_requires_verified_self_and_only_claims_proven_root_lineage() {
        let f = Fixture::new();
        f.own();
        let request = catalog::Request::Session(catalog::Session::Context { session_ref: None });
        assert_eq!(
            payload(f.invoke(request.clone(), never))["code"],
            "self_binding_required"
        );
        let who = ConnectionIdentity::new(
            identity("alice").caller().clone(),
            Some(VerifiedSelfBinding {
                principal: PrincipalId("alice".into()),
                session: SessionRef("owned".into()),
            }),
        );
        let result = payload(
            handle(
                &who,
                None,
                &request,
                &f.policy,
                &f.policy.instance,
                &f.root,
                &never,
            )
            .unwrap(),
        );
        assert_eq!(result["session_ref"], "owned");
        assert_eq!(result["lineage"]["parent_ref"], Value::Null);
    }
    #[test]
    fn messages_resolve_authorized_session_link() {
        let f = Fixture::new();
        f.own();
        let request = catalog::Request::Session(catalog::Session::Messages {
            session_ref: "https://agent.bezrabotnyi.com/#/session/opencode%3Anative-owned".into(),
            cursor: None,
            last: None,
        });
        let result = payload(f.invoke(request, |method, params| {
            assert_eq!(method, "getSessionMessages");
            assert_eq!(params["id"], "native-owned");
            Ok(json!([]))
        }));
        assert_eq!(result["session_ref"], "owned");
    }


#[test]
fn canonical_semantic_corpus_matches_word_visibility_and_fresh_revocation() {
    let f=Fixture::new(); // synthetic opencode owner and genuine creation proof
    f.create("alice","own",&f.policy.instance,"native-own");
    f.create("bob","hidden",&f.policy.instance,"native-hidden");
    let other=InstanceRef{node:f.policy.instance.node.clone(),instance_id:"other-instance".into()};
    f.create("alice","other-instance",&other,"native-other");
    let same=|| {
        let lexical=registered_corpus_with_limit(&identity("alice"),&f.policy,&f.policy.instance,REGISTRY_LIMIT,None).unwrap();
        let db=read_store(&f.policy).unwrap();
        let (semantic,truncated)=herder::rag::scope::registered_visible(&db,&f.policy.principal.0,&f.policy.instance,&f.policy.generation,&f.policy.harness,REGISTRY_LIMIT).unwrap();
        assert_eq!(lexical.sessions,semantic);
        assert_eq!(lexical.truncated,truncated);
        semantic
    };
    assert_eq!(same().iter().map(|(r,_)|r.0.as_str()).collect::<Vec<_>>(),["own"]);
    // Change only the disposable fixture's durable admission proof, as an
    // adverse revocation after a vector request was already in flight.
    Writer::open_file(&f.policy.db).unwrap().connection()
        .execute("UPDATE intents SET state='rejected' WHERE intent_id='own'",[]).unwrap();
    assert!(same().is_empty());
}


#[test]
fn internal_main_session_page_selects_recent_activity_before_the_fifty_row_limit() {
    let f = Fixture::new();
    let now = super::super::super::registry_cleanup::now_ms();
    let old = now - herder::application::coordination::channel::TERM_MS - 1;
    let mut native = Vec::new();
    // A large number of newer registrations with old activity must not push
    // an older, active registration out of the one bounded result.
    for (id, at) in [("active-a", now-30_000), ("active-b", now-10_000)] {
        f.create("alice", id, &f.policy.instance, id);
        native.push(json!({"id":id,"lastActivity":at,"status":"idle","meta":{"startSign":"terminal"}}));
    }
    for i in 0..55 {
        let id = format!("stale-{i:02}");
        f.create("alice", &id, &f.policy.instance, &id);
        native.push(json!({"id":id,"lastActivity":old,"status":"idle"}));
    }
    f.create("bob", "foreign", &f.policy.instance, "foreign");
    native.push(json!({"id":"foreign","lastActivity":now-1,"status":"running"}));
    f.create("alice","room",&f.policy.instance,"chan_fixture");
    f.create("alice","thread",&f.policy.instance,"fixture-thread");
    native.push(json!({"id":"chan_fixture","lastActivity":old,"meta":{"claudeWeb":true,"kind":"project"}}));
    native.push(json!({"id":"fixture-thread","lastActivity":now-20_000,"parentThreadId":"chan_fixture",
        "meta":{"claudeWeb":true,"kind":"thread","startSign":"project_thread"}}));
    let req = catalog::Request::Sessions(catalog::Sessions::List {
        project_ref:None,node_ref:Some(f.policy.instance.node.0.clone()),
        instance_ref:Some(f.policy.instance.instance_id.clone()),cursor:None,scope:None,
        archived:Some(false),parent:None,limit:None,status:None,panel_snapshot:false,
        main_session_recent:true,cost_days:None,
    });
    let calls = Cell::new(0);
    let response = payload(f.invoke(req, |method: &str, _: Value| {
        assert_eq!(method, "listSessions");
        calls.set(calls.get()+1);
        Ok(json!(native))
    }));
    assert_eq!(calls.get(),1);
    assert_eq!(response["main_session_recent"],true);
    assert_eq!(response["complete"],true);
    assert!(response["next_cursor"].is_null());
    let refs: Vec<_> = response["sessions"].as_array().unwrap().iter()
        .map(|row| row["session_ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["active-b", "thread", "active-a", "room"]);
    assert!(catalog::dispatch("session_list", json!({"main_session_recent":true})).is_err());
}


#[test]
fn recent_page_does_not_invent_complete_coverage_or_exceed_the_bound() {
    let now = 3 * herder::application::coordination::channel::TERM_MS;
    let rows: Vec<_> = (0..51).map(|i|json!({"id":format!("n-{i}"),"session_ref":format!("s-{i}"),
        "lastActivity":now-i-1})).collect();
    let page = super::super::listing::recent_main_session_page(json!({"sessions":rows,
        "complete":true,"native_coverage_complete":true}), now).unwrap();
    assert_eq!(page["complete"],false);
    assert_eq!(page["sessions"].as_array().unwrap().len(),50);
    let absent = super::super::listing::recent_main_session_page(json!({"sessions":[],
        "complete":true,"native_coverage_complete":false}),now).unwrap();
    assert_eq!(absent["complete"],false);
    assert_eq!(absent["main_session_recent_coverage"],false);
}
