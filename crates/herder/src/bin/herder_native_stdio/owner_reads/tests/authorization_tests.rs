use super::*;

    #[test]
    fn unregistered_foreign_and_wrong_principal_never_fetch_native() {
        let f = Fixture::new();
        f.own();
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        for session in ["arbitrary-native", "foreign"] {
            assert_eq!(
                payload(f.invoke(export(session, catalog::ExportFormat::Native), never))["code"],
                "unauthorized"
            );
        }
        for who in [
            identity("bob"),
            ConnectionIdentity::new(Caller::Unknown, None),
            ConnectionIdentity::new(Caller::NodeCredential, None),
        ] {
            assert_eq!(
                payload(
                    handle(
                        &who,
                        None,
                        &sessions(),
                        &f.policy,
                        &f.policy.instance,
                        &f.root,
                        &never
                    )
                    .unwrap()
                )["code"],
                "unauthorized"
            );
        }
        let mut wrong = f.policy.instance.clone();
        wrong.instance_id = "elsewhere".into();
        assert_eq!(
            payload(
                handle(
                    &identity("alice"),
                    None,
                    &sessions(),
                    &f.policy,
                    &wrong,
                    &f.root,
                    &never
                )
                .unwrap()
            )["code"],
            "unauthorized"
        );
    }
    #[test]
    fn export_preserves_binary_payload_provenance_and_incompleteness() {
        let f = Fixture::new();
        f.own();
        let calls = Cell::new(0);
        let result = payload(f.invoke(
            export("owned", catalog::ExportFormat::Native),
            |method, params| {
                calls.set(calls.get() + 1);
                assert_eq!(method, "getRawTranscript");
                assert_eq!(params, json!({"id":"native-owned"}));
                Ok(raw())
            },
        ));
        assert_eq!(calls.get(), 1);
        for key in [
            "bytes_base64",
            "complete",
            "source",
            "timestampCoverage",
            "limitations",
        ] {
            assert_eq!(result[key], raw()[key]);
        }
        assert_eq!(result["format"], "native");
        assert_eq!(
            payload(f.invoke(export("owned", catalog::ExportFormat::Common), never))["code"],
            "unsupported_format"
        );
    }
    #[test]
    fn sessions_do_not_adopt_native_discovery_and_filter_instance_and_principal() {
        let f = Fixture::new();
        f.own();
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        let mut other = f.policy.instance.clone();
        other.node.0 = "other-node".into();
        f.create("alice", "other-node", &other, "native-owned");
        let result = payload(f.invoke(sessions(),|method,_| {
            assert_eq!(method,"listSessions");
            Ok(json!([{"id":"native-owned","cwd":"/allowed","status":"stopped"},{"id":"native-foreign","cwd":"/secret"},{"id":"unregistered","cwd":"/secret"}]))
        }));
        assert_eq!(result["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(result["sessions"][0]["session_ref"], "owned");
        assert_eq!(
            result["sessions"][0]["human_stop"]["held"], false,
            "native stopped/idle display must not substitute for the durable HumanStop store"
        );
        assert!(!result.to_string().contains("secret"));
        assert_eq!(result["complete"], true);
        assert_eq!(
            payload(f.invoke(export("unregistered", catalog::ExportFormat::Native), never))["code"],
            "unauthorized"
        );
    }

    #[test]
    fn list_snapshot_survives_pending_commit() {
        let f = Fixture::new();
        f.own();
        let p = &f.policy;
        let id = identity("alice");
        let session = SessionRef("owned".into());
        let grant = session_read_grant(&id, p, &p.instance, &session).unwrap();
        let authority = ScopedAuthority::new(p.db.clone(), p.gate.clone(), p.generation.clone()).unwrap();
        let reader = checked_store(p, || authority.list_read().map_err(|_| "scope_unavailable"), |r| r.connection()).unwrap();
        let writer = Connection::open(&p.db).unwrap();
        writer.busy_timeout(std::time::Duration::ZERO).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE; CREATE TABLE pending_test(i)").unwrap();
        assert_eq!(writer.execute_batch("COMMIT").unwrap_err().sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy));
        assert!(reader.resolve(&id, &[grant], &session, &p.instance).is_ok());
        drop(reader);
        writer.execute_batch("COMMIT").unwrap();
    }

    #[test]
    fn sessions_list_reads_global_session_and_inherited_humanstop_fail_closed() {
        let f = Fixture::new();
        f.own();
        let id = identity("alice");
        let session = SessionRef("owned".into());
        let grant = session_read_grant(&id, &f.policy, &f.policy.instance, &session).unwrap();
        let authority = ScopedAuthority::new(
            f.policy.db.clone(),
            f.policy.gate.clone(),
            f.policy.generation.clone(),
        )
        .unwrap();
        assert!(
            !authority
                .human_stop_held(&id, &[grant.clone()], &session, &f.policy.instance)
                .unwrap()
        );

        // Legacy inherited holds are matched through the pinned session scope.
        let db = Connection::open(&f.policy.db).unwrap();
        db.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            |_| Ok(3),
        )
        .unwrap();
        db.execute("INSERT INTO holds(session_ref,reason,created_at,released_at) VALUES('session:owned','inherited fixture','now',NULL)", []).unwrap();
        drop(db);
        assert!(
            authority
                .human_stop_held(&id, &[grant.clone()], &session, &f.policy.instance)
                .unwrap()
        );

        let session_only_address = f.create(
            "alice",
            "session-only",
            &f.policy.instance,
            "native-session-only",
        );
        let session_only = SessionRef("session-only".into());
        let session_only_grant =
            session_read_grant(&id, &f.policy, &f.policy.instance, &session_only).unwrap();
        let stop_grants = vec![
            grant.clone(),
            Grant {
                principal: PrincipalId("alice".into()),
                action: Action::Write,
                resource: PrivateResource::Resource("humanstop:global".into()),
            },
            Grant {
                principal: PrincipalId("alice".into()),
                action: Action::Write,
                resource: PrivateResource::Session(session.clone()),
            },
        ];
        let mut session_scope_grants = stop_grants.clone();
        session_scope_grants.push(Grant {
            principal: PrincipalId("alice".into()),
            action: Action::Write,
            resource: PrivateResource::Session(session_only.clone()),
        });
        assert_eq!(
            authority
                .stop(
                    &id,
                    &session_scope_grants,
                    "session:session-only",
                    "fixture",
                    "now"
                )
                .unwrap(),
            herder::application::scoped_stop::StopDisposition::HeldBeforeHandoff
        );
        assert!(
            authority
                .human_stop_held(
                    &id,
                    &[session_only_grant],
                    &session_only,
                    &f.policy.instance
                )
                .unwrap()
        );
        assert_eq!(
            session_only_address.native_session_id,
            "native-session-only"
        );

        f.create(
            "alice",
            "global-only",
            &f.policy.instance,
            "native-global-only",
        );
        assert_eq!(
            authority
                .stop(&id, &stop_grants, "global", "fixture", "now")
                .unwrap(),
            herder::application::scoped_stop::StopDisposition::HeldBeforeHandoff
        );
        let held_row = payload(f.invoke(sessions(), |_, _| {
            Ok(json!([{"id":"native-owned","status":"idle"}]))
        }));
        assert_eq!(held_row["sessions"][0]["human_stop"]["held"], true);

        let bad_authority = ScopedAuthority::new(
            f.policy.db.clone(),
            f.policy.gate.clone(),
            "stale-generation".into(),
        )
        .unwrap();
        assert!(
            bad_authority
                .human_stop_held(&id, &[grant.clone()], &session, &f.policy.instance)
                .is_err(),
            "stale authority must be UNKNOWN/error, never held=false"
        );
        assert!(
            authority
                .human_stop_held(&id, &[], &session, &f.policy.instance)
                .is_err(),
            "missing session authorization must fail closed"
        );
    }
    #[test]
    fn stale_generation_and_replaced_gate_fail_closed() {
        let mut f = Fixture::new();
        f.own();
        f.policy.generation = "old-generation".into();
        assert_eq!(
            payload(f.invoke(sessions(), never))["code"],
            "scope_unavailable"
        );
        f.policy.generation = "generation".into();
        fs::rename(&f.policy.gate, f.root.join("old-gate")).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&f.policy.gate)
            .unwrap();
        assert_eq!(
            payload(f.invoke(export("owned", catalog::ExportFormat::Native), never))["code"],
            "unauthorized"
        );
    }
    #[test]
    fn search_filters_before_count_and_reports_partial_even_for_complete_index_rows() {
        let f = Fixture::new();
        let own = f.own();
        let foreign = f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        f.index(&[(own, "needle public"), (foreign, "needle forbiddensecret")]);
        let result = payload(f.invoke(
            catalog::Request::Search(catalog::Search::Search {
                query: "needle".into(),
                project_ref: None,
                cursor: None,
            }),
            |method, params| {
                if method == "listSessions" {
                    return Ok(json!([]));
                }
                assert_eq!(method, "getRawTranscript");
                assert_eq!(params["id"], "native-owned");
                Ok(raw_text("needle public", false))
            },
        ));
        assert_eq!(result["total_hits"], 1);
        assert_eq!(result["coverage"], "partial");
        assert_eq!(result["hits"][0]["session_ref"], "owned");
        assert!(!result.to_string().contains("forbiddensecret"));
    }
    #[test]
    fn search_matches_authorized_metadata_substrings() {
        let f = Fixture::new();
        f.own();
        f.create("bob", "foreign", &f.policy.instance, "native-foreign");
        f.index(&[]);
        let result = payload(f.invoke(search("needletitle"), |method, _| match method {
            "listSessions" => Ok(json!([
                {"id":"native-owned", "name":"A NeedleTitle Example", "cwd":"/work"},
                {"id":"native-foreign", "name":"NeedleTitle private"}
            ])),
            "getRawTranscript" => Ok(raw_text("unrelated", true)),
            _ => panic!("unexpected native method {method}"),
        }));
        assert_eq!(result["total_hits"], 1, "{result}");
        assert_eq!(result["hits"][0]["session_ref"], "owned");
        assert!(!result.to_string().contains("foreign"));
        for query in ["tive-own", "/wor"] {
            let result = payload(f.invoke(search(query), |method, _| match method {
                "listSessions" => Ok(json!([{"id":"native-owned", "cwd":"/work"}])),
                "getRawTranscript" => Ok(raw_text("unrelated", true)),
                _ => panic!("unexpected native method {method}"),
            }));
            assert_eq!(
                result["hits"][0]["session_ref"], "owned",
                "{query}: {result}"
            );
        }
    }
