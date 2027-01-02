use super::*;

    #[test]
    fn catalog_has_unique_names_and_no_legacy_workspace() {
        let names: std::collections::HashSet<_> = TOOL_NAMES.iter().collect();
        assert_eq!(names.len(), TOOL_NAMES.len());
        assert_eq!(names.len(), discovery().len());
        let resources: Vec<_> = TOOL_NAMES.iter().filter(|name| name.starts_with("resource_")).collect();
        assert_eq!(resources, [&"resource_status", &"resource_acquire", &"resource_lease_release"]);
        assert!(!names.contains(&"workspace"));
    }

    #[test]
    fn mailbox_tool_descriptions_restore_the_notice_instructions() {
        let tools = discovery();
        for (name, hints) in [
            ("mailbox_read", ["help:true", "topic and me", "shown in the notice", "forgot"]),
            ("mailbox_post", ["including ~code", "replyTo", "Answer <topic>#<number>:", "no tool call after it"]),
        ] {
            let tool = tools.iter().find(|tool| tool.name == name).expect(name);
            for hint in hints {
                assert!(tool.description.contains(hint), "{name}: missing {hint}");
            }
        }
    }

    #[test]
    fn claude_project_export_is_in_the_native_tool_contract() {
        let tool = discovery()
            .into_iter()
            .find(|tool| tool.name == "session_export")
            .expect("session_export tool");
        let arguments = json!({
            "session_ref": "claude-web",
            "format": "claude_project",
            "outputDir": "/tmp/claude-export",
            "document": {
                "coordinator": {"id": "coordinator"},
                "projects": []
            }
        });
        assert!(
            jsonschema::validator_for(&tool.input_schema)
                .expect("valid tool schema")
                .is_valid(&arguments),
            "{:#}",
            tool.input_schema
        );
    }

    #[test]
    fn public_catalog_uses_flat_workflow_accounts_and_session_operations() {
        let names: std::collections::HashSet<_> = TOOL_NAMES.iter().copied().collect();
        assert!(names.contains("workflow_list") && !names.contains("workflow_block_list"));
        for hidden in FLAT.iter().skip(ADVERTISED.len()) {
            assert!(!names.contains(hidden.name), "{}", hidden.name);
        }
        assert!(names.contains("account_list"));
        assert!(!names.contains("block"));
        assert!(!names.contains("session_queue"));
        assert!(!names.contains("launch_codex_cloud"));
        assert!(!names.contains("list_codex_cloud_accounts"));

        assert!(dispatch("account_list", json!({})).is_ok());
        assert!(
            dispatch(
                "session_create_cloud",
                json!({
                    "prompt":"p", "name":"n",
                    "sender":{"hostId":"h","harness":"claude","nativeSessionId":"s"}
                })
            )
            .is_ok()
        );
        assert!(
            dispatch(
                "session_queue_get",
                json!({
                    "hostId":"h", "harness":"zcode", "sessionId":"s"
                })
            )
            .is_ok()
        );
        assert!(
            dispatch(
                "session_queue_resume",
                json!({
                    "hostId":"h", "harness":"zcode", "sessionId":"s",
                    "inputId":"k", "expectedRevision":2
                })
            )
            .is_ok()
        );
    }

    #[test]
    fn session_search_flat_tools_are_read_only_and_default_to_bounded_reads() {
        let tools = definitions(FLAT);
        for name in ["session_search", "session_last_assistant"] {
            let tool = tools
                .iter()
                .find(|tool| tool.name == name)
                .expect("flat tool");
            assert!(tool.read_only_hint);
            assert!(tool.input_schema["properties"].get("action").is_none());
        }
        let read = dispatch(
            "session_search",
            json!({"session_ref":"s","query":"needle"}),
        )
        .unwrap();
        assert_eq!(read.access, Access::Read);
        let Request::Session(session) = read.request else {
            panic!("session request");
        };
        assert_eq!(
            serde_json::to_value(session).unwrap(),
            json!({"action":"search","session_ref":"s","query":"needle","limit":5,"around":1})
        );
        let read = dispatch("session_last_assistant", json!({"session_ref":"s"})).unwrap();
        assert_eq!(read.access, Access::Read);
        let Request::Session(session) = read.request else {
            panic!("session request");
        };
        assert_eq!(
            serde_json::to_value(session).unwrap(),
            json!({"action":"last_assistant","session_ref":"s"})
        );
    }

    #[test]
    fn session_search_flat_tools_validate_limits_and_reject_extra_history_fields() {
        for args in [
            json!({"session_ref":"s","query":"x","limit":0}),
            json!({"session_ref":"s","query":"x","limit":21}),
            json!({"session_ref":"s","query":"x","around":4}),
            json!({"session_ref":"s","query":"x","around":-1}),
            json!({"session_ref":"s","query":"x","cursor":"all"}),
            json!({"session_ref":"s","query":"x","action":"messages"}),
        ] {
            assert!(dispatch("session_search", args).is_err());
        }
        let read = dispatch(
            "session_search",
            json!({"session_ref":"s","query":"x","limit":"20","around":"0"}),
        )
        .unwrap();
        assert_eq!(read.access, Access::Read);
        assert!(
            dispatch(
                "session_last_assistant",
                json!({"session_ref":"s","limit":200})
            )
            .is_err()
        );
    }

    #[test]
    fn discovery_and_dispatch_agree_on_flat_rows() {
        assert_eq!(discovery().len(), ADVERTISED.len());
        let tools = definitions(FLAT);
        for row in FLAT {
            let tool = tools
                .iter()
                .find(|tool| tool.name == row.name)
                .unwrap();
            assert_eq!(tool.input_schema["type"], "object", "{}", row.name);
            assert!(tool.input_schema.get("action").is_none(), "{}", row.name);
            assert!(tool.input_schema.get("oneOf").is_none(), "{}", row.name);
            assert_eq!(tool.read_only_hint, row.read_only, "{}", row.name);
        }
        let cases = [
            ("discover_nodes", json!({}), Access::Read),
            (
                "session_queue_get",
                json!({"hostId":"n","harness":"zcode","sessionId":"s"}),
                Access::Read,
            ),
            (
                "session_queue_resume",
                json!({"hostId":"n","harness":"zcode","sessionId":"s","inputId":"k","expectedRevision":2}),
                Access::Mutate,
            ),
            (
                "deliver_receipt",
                json!({"session_ref":"s","request_key":"k"}),
                Access::Read,
            ),
            (
                "workflow_run",
                json!({"name":"n","args":{}}),
                Access::Mutate,
            ),
            (
                "wait_await",
                json!({"target":{"kind":"session","session_ref":"s"}}),
                Access::Read,
            ),
            ("resource_status", json!({"resource_ref":"r"}), Access::Read),
            ("resource_status", json!({}), Access::Read),
            (
                "config_get",
                json!({"target":{"type":"node","node_ref":"n"},"key":"k"}),
                Access::Read,
            ),
            (
                "human_request_get",
                json!({"session_ref":"s","request_id":"id"}),
                Access::Read,
            ),
            ("project_memory_read", json!({"topic":"p"}), Access::Read),
            (
                "worker_update",
                json!({"project":"p","harness":"codex","sessionId":"s","state":"working"}),
                Access::Mutate,
            ),
        ];
        for (name, args, access) in cases {
            let dispatched = dispatch(name, args.clone()).unwrap();
            assert_eq!(dispatched.access, access, "{name}");
            let row = flat(name).unwrap();
            let mut legacy = args;
            if let Some(action) = row.action {
                legacy["action"] = json!(action);
            }
            let legacy = dispatch(row.tool, legacy).unwrap();
            assert_eq!(dispatched.request, legacy.request, "{name}");
            assert!(dispatch(name, json!({"action":"wrong"})).is_err(), "{name}");
        }
    }

    #[test]
    fn flat_catalog_covers_declared_actions_and_coordination_schemas() {
        for &(tool, action, access) in CATALOG_ACTIONS {
            let rows: Vec<_> = FLAT
                .iter()
                .filter(|row| {
                    row.tool == tool
                        && (row.action == Some(action)
                            || row.name == tool
                                && row.action.is_none()
                                && matches!(tool, "job_list" | "job_get" | "job_cancel"))
                })
                .collect();
            assert_eq!(
                rows.len(),
                1,
                "missing or duplicate flat row for {tool}.{action}"
            );
            assert_eq!(rows[0].read_only, access == Access::Read, "{tool}.{action}");
        }
        for row in FLAT {
            if let Some(action) = row.action
                && legacy_schema(row.tool).is_some()
            {
                assert_eq!(
                    action_access(row.tool, action),
                    Some(if row.read_only {
                        Access::Read
                    } else {
                        Access::Mutate
                    }),
                    "flat row is not declared by its legacy action: {}",
                    row.name
                );
            } else if legacy_schema(row.tool).is_none() {
                assert!(
                    coordination_schema(row.name).is_some(),
                    "missing coordination schema for {}",
                    row.name
                );
            }
        }
    }

    #[test]
    fn every_tool_advertises_a_non_stub_object_schema() {
        for tool in definitions(FLAT) {
            let schema = &tool.input_schema;
            assert_eq!(schema["type"], "object", "{}", tool.name);
            assert!(
                ["properties", "$ref", "$defs", "oneOf", "anyOf"]
                    .iter()
                    .any(|key| schema.get(key).is_some()),
                "{} advertises a stub input schema",
                tool.name
            );
        }
    }
