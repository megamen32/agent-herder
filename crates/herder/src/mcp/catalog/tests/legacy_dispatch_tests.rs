use super::*;

    #[test]
    fn coordination_operations_have_one_typed_flat_row_and_safe_hints() {
        for name in [
            "coordination_note_create",
            "coordination_note_list",
            "coordination_note_get",
            "coordination_note_update",
            "coordination_note_delete",
            "coordination_ownership_read",
            "coordination_ownership_claim",
            "coordination_ownership_answer",
            "message_reaction",
            "human_messages",
            "project_digest_presence",
            "project_digest_queue",
            "project_digest_flush",
            "project_memory_read",
            "project_memory_write",
            "worker_list",
            "worker_update",
            "worker_resolve",
            "worker_reopen",
            "project_integration_status",
            "project_integration_inventory",
        ] {
            assert_eq!(
                FLAT.iter().filter(|row| row.name == name).count(),
                1,
                "{name}"
            );
            assert!(coordination_schema(name).is_some(), "{name}");
        }
        assert!(!flat("message_reaction").unwrap().read_only);
        assert!(!flat("coordination_ownership_read").unwrap().read_only);
        assert_eq!(
            dispatch(
                "coordination_ownership_read",
                json!({"reader_session_id":"session:reader"})
            )
            .unwrap()
            .access,
            Access::Mutate
        );
        assert!(coordination_is_read(
            "message_reaction",
            &json!({"project":"p","harness":"h","sessionId":"s","messageId":"m"})
        ));
        assert!(!coordination_is_read(
            "message_reaction",
            &json!({"project":"p","harness":"h","sessionId":"s","messageId":"m","ack":{"actor":"a","reaction":"ok"}})
        ));
    }

    #[test]
    fn every_flat_row_dispatches_like_its_legacy_route() {
        let tools = definitions(FLAT);
        for row in FLAT {
            let tool = tools
                .iter()
                .find(|tool| tool.name == row.name)
                .unwrap_or_else(|| panic!("missing discovery row {}", row.name));
            let args = sample_arguments(tool);
            let validator = jsonschema::validator_for(&tool.input_schema).unwrap();
            assert!(
                validator.is_valid(&args),
                "invalid sample for {}: {args}",
                row.name
            );
            let flat = dispatch(row.name, args.clone())
                .unwrap_or_else(|error| panic!("flat dispatch failed for {}: {error:?}", row.name));
            let mut legacy_args = args;
            if let Some(action) = row.action {
                legacy_args["action"] = Value::String(action.into());
            }
            let legacy = dispatch(row.tool, legacy_args).unwrap_or_else(|error| {
                panic!("legacy dispatch failed for {}: {error:?}", row.name)
            });
            assert_eq!(
                flat.request, legacy.request,
                "request mismatch for {}",
                row.name
            );
            assert_eq!(
                flat.access, legacy.access,
                "access mismatch for {}",
                row.name
            );
            assert!(
                dispatch(row.name, json!({"action":"caller-supplied"})).is_err(),
                "flat tool accepted action for {}",
                row.name
            );
        }
    }

    #[test]
    fn workflow_resume_and_artifact_dispatch_with_expected_access() {
        let resume = dispatch(
            "workflow_resume",
            json!({"run_id":"run","source":"same","rerun":[]}),
        )
        .unwrap();
        assert_eq!(resume.access, Access::Mutate);
        assert!(matches!(
            resume.request,
            Request::Workflow(Workflow::Resume { .. })
        ));
        let artifact =
            dispatch("workflow_artifact", json!({"run_id":"run","id":"report"})).unwrap();
        assert_eq!(artifact.access, Access::Read);
        assert!(matches!(
            artifact.request,
            Request::Workflow(Workflow::Artifact { .. })
        ));
    }

    #[test]
    fn repository_call_sites_use_flat_tool_names() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        source_files(&root.join("src"), &mut files);
        source_files(&root.join("tests"), &mut files);
        source_files(&root.parent().unwrap().join("herder-http"), &mut files);
        source_files(&root.parent().unwrap().join("herder-compat"), &mut files);
        source_files(
            &root.parent().unwrap().parent().unwrap().join("deploy"),
            &mut files,
        );
        let markers = ["dispatch(\"", "CallToolRequestParams::new(\"", "herder(\""];
        for path in files {
            if path.ends_with("mcp/catalog.rs")
                || path.parent().is_some_and(|dir| dir.ends_with("mcp/catalog") || dir.ends_with("mcp/catalog/tests"))
                // Rollback fixtures intentionally model the pre-flat catalog.
                || path.ends_with("process-leases-rollout-test.py")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for name in LEGACY_TOOL_NAMES {
                for marker in markers {
                    let needle = format!("{marker}{name}\"");
                    assert!(
                        !text.contains(&needle),
                        "legacy call site {needle} in {}",
                        path.display()
                    );
                }
                for needle in [
                    format!("\"name\":\"{name}\""),
                    format!("\"name\": \"{name}\""),
                    format!("'name':'{name}'"),
                    format!("Mcp-Name: {name}"),
                ] {
                    assert!(
                        !text.contains(&needle),
                        "legacy call site {needle} in {}",
                        path.display()
                    );
                }
            }
        }
    }

    #[test]
    fn discovery_excludes_legacy_names_and_keeps_their_dispatch_aliases() {
        let names: std::collections::HashSet<_> =
            discovery().into_iter().map(|tool| tool.name).collect();
        for name in LEGACY_TOOL_NAMES {
            assert!(
                !names.contains(name),
                "legacy name still advertised: {name}"
            );
        }
        let input = json!({"action":"nodes"});
        assert!(dispatch("discover", input.clone()).is_ok());
        assert_eq!(
            legacy_deprecation("discover", &input).unwrap()["use"],
            "discover_nodes"
        );
    }

    #[test]
    fn legacy_aliases_dispatch_with_deprecation_metadata() {
        let cases = [
            (
                "session_queue",
                json!({"action":"get","hostId":"n","harness":"zcode","sessionId":"s"}),
                "session_queue_get",
            ),
            (
                "session_queue_processing_get",
                json!({"hostId":"n","harness":"zcode","sessionId":"s"}),
                "session_queue_get",
            ),
            (
                "session_queue_processing_resume",
                json!({"hostId":"n","harness":"zcode","sessionId":"s","inputId":"i","expectedRevision":1}),
                "session_queue_resume",
            ),
            ("export", json!({"session_ref":"s"}), "session_export"),
            (
                "project_digest",
                json!({"action":"queue","project":"p","id":"i","text":"t"}),
                "project_digest_queue",
            ),
            (
                "agent_herder_search",
                json!({"query":"q"}),
                "search_transcripts",
            ),
        ];
        for (legacy, input, flat_name) in cases {
            let parsed = dispatch(legacy, input.clone())
                .unwrap_or_else(|error| panic!("{legacy} did not dispatch: {error:?}"));
            assert_eq!(
                legacy_deprecation(legacy, &input).unwrap()["use"],
                flat_name,
                "missing deprecation target for {legacy}"
            );
            assert_eq!(
                routed_tool(legacy),
                if legacy == "agent_herder_search" {
                    "search"
                } else {
                    routed_tool(flat_name)
                }
            );
            if legacy == "session_queue_processing_get" {
                assert_eq!(parsed.access, Access::Read);
            }
        }
    }

    #[test]
    fn legacy_indexed_search_with_mode_uses_transcripts_and_maps_project() {
        let input = json!({"action":"search","query":"q","mode":"hybrid","project_ref":"p"});
        let hint = legacy_deprecation("search", &input).unwrap();
        assert_eq!(hint["use"], "search_transcripts");
        assert_eq!(hint["argument_renames"]["project_ref"], "project");
        let parsed = dispatch("search", input).unwrap();
        match parsed.request {
            Request::Search(Search::Indexed(filters)) => {
                assert_eq!(filters.project.as_deref(), Some("p"));
            }
            other => panic!("unexpected search request: {other:?}"),
        }
        assert_eq!(
            legacy_deprecation("search", &json!({"action":"search","query":"q"})).unwrap()["use"],
            "search_sessions"
        );
    }

    #[test]
    fn cloud_fields_under_session_create_are_rejected_before_cloud_dispatch() {
        let input = json!({
            "name":"cloud-name",
            "prompt":"cloud prompt",
            "mode":"generic",
            "sender":{"hostId":"host","harness":"claude","nativeSessionId":"native"}
        });
        assert!(dispatch("session_create", input.clone()).is_err());
        assert!(matches!(
            dispatch("session_create_cloud", input),
            Ok(Dispatched {
                request: Request::Create(Create::Cloud { .. }),
                ..
            })
        ));
    }

    #[test]
    fn flat_to_legacy_adds_the_declared_action() {
        let (name, args) = flat_to_legacy(
            "session_create_cloud",
            json!({"prompt":"p","sender":{"hostId":"h"}}),
        )
        .unwrap();
        assert_eq!(name, "create");
        assert_eq!(args["action"], "cloud");
    }

    #[test]
    fn flat_search_sessions_rejects_indexed_compatibility_fields() {
        assert!(matches!(
            dispatch("search_sessions", json!({"query":"q", "mode":"hybrid"})),
            Err(DispatchError::InvalidInput(_))
        ));
    }
