use super::*;

    #[test]
    fn child_create_parent_is_a_session_reference() {
        for (parent, valid) in [(json!("session:room"), true), (json!({"id":"room"}), false)] {
            let args = json!({"instance_ref":"i", "parent":parent, "prompt":"hello", "request_key":"k"});
            assert_eq!(dispatch("session_create", args).is_ok(), valid);
        }
    }

    #[test]
    fn a_workflow_runs_without_arguments() {
        assert!(dispatch("workflow_run", json!({"name":"nightly"})).is_ok());
    }

    #[test]
    fn ownership_claim_schema_requires_question_id() {
        let schema = coordination_schema("coordination_ownership_claim").unwrap();
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("questionId"))
        );
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(!validator.is_valid(&json!({"readerSessionId":"reader"})));
    }

    #[test]
    fn independent_schema_validator_agrees_with_dispatch_on_nested_extra_fields() {
        let cases = [
            (
                "resource_list",
                json!({"scope":{"type":"global"}}),
                "/scope",
            ),
            (
                "resource_list",
                json!({"scope":{"type":"project","project_ref":"p"}}),
                "/scope",
            ),
            (
                "resource_list",
                json!({"scope":{"type":"node","node_ref":"n"}}),
                "/scope",
            ),
            ("resource_list", json!({"kind":{"type":"device"}}), "/kind"),
            (
                "resource_list",
                json!({"kind":{"type":"other","name":"x"}}),
                "/kind",
            ),
            (
                "resource_register",
                json!({"resource_ref":"r","scope":{"type":"global"},"kind":{"type":"device"},"external_ref":"e","authority_ref":"a","attachment":{"node_ref":"n","availability":"available","observed_at":"t"}}),
                "/attachment",
            ),
            (
                "resource_declare",
                json!({"resource_ref":"r","declaration":{"operation":"remove","declaration_ref":"d"}}),
                "/declaration",
            ),
            (
                "resource_declare",
                json!({"resource_ref":"r","declaration":{"operation":"set","worktree":"w","scope":"s","purpose":"p","expires_at":"t"}}),
                "/declaration",
            ),
            (
                "automation_create",
                json!({"session_ref":"s","rule":{"kind":"schedule","expression":"*","timezone":"UTC"},"request_key":"k"}),
                "/rule",
            ),
            (
                "automation_create",
                json!({"session_ref":"s","rule":{"kind":"autopilot","instructions":"i"},"request_key":"k"}),
                "/rule",
            ),
            (
                "config_get",
                json!({"target":{"type":"node","node_ref":"n"},"key":"k"}),
                "/target",
            ),
            (
                "config_get",
                json!({"target":{"type":"instance","instance_ref":"i"},"key":"k"}),
                "/target",
            ),
            (
                "config_get",
                json!({"target":{"type":"session","session_ref":"s"},"key":"k"}),
                "/target",
            ),
        ];
        let tools = definitions(FLAT);
        for (name, mut value, pointer) in cases {
            let schema = &tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap()
                .input_schema;
            let validator = jsonschema::validator_for(schema).unwrap();
            assert!(
                validator.is_valid(&value),
                "schema rejected {name}: {value}"
            );
            assert!(
                dispatch(name, value.clone()).is_ok(),
                "dispatch rejected {name}: {value}"
            );
            value
                .pointer_mut(pointer)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("unexpected".into(), json!(true));
            assert!(
                !validator.is_valid(&value),
                "schema accepted {name}: {value}"
            );
            assert!(
                dispatch(name, value.clone()).is_err(),
                "dispatch accepted {name}: {value}"
            );
        }
    }
    #[test]
    fn discriminator_required_and_unknown_fields_rejected() {
        assert!(parses::<Discover>(
            json!({"action":"models","instance_ref":"i"})
        ));
        assert!(!parses::<Discover>(json!({"instance_ref":"i"})));
        assert!(!parses::<Discover>(
            json!({"action":"models","instance_ref":"i","extra":true})
        ));
        assert!(!parses::<Session>(json!({"action":"context","self":"s"})));
        assert!(!parses::<Deliver>(
            json!({"action":"session","session_ref":"s","message":"m","mode":"implicit","request_key":"k"})
        ));
    }

    #[test]
    fn workflow_owner_scope_is_accepted_for_routing() {
        assert!(parses::<Workflow>(json!({
            "action":"save",
            "instance_ref":"codex-local",
            "name":"smoke",
            "source":"globalThis.main = async function main() { return true; }"
        })));
        assert!(parses::<Workflow>(json!({
            "action":"run",
            "instance_ref":"codex-local",
            "name":"smoke",
            "args":{}
        })));
        assert!(parses::<Workflow>(json!({
            "action":"status",
            "instance_ref":"codex-local",
            "run_id":"run"
        })));
    }
    #[test]
    fn workflow_catalog_and_jobs_accept_explicit_instance() {
        let list = json!({"action":"list","instance_ref":"codex-local"});
        assert!(parses::<Workflow>(list.clone()));
        assert!(parses::<Block>(list));
        assert!(parses::<JobList>(json!({"instance_ref":"codex-local"})));
        let get = json!({"jobId":"job-1","instance_ref":"codex-local"});
        assert!(parses::<JobGet>(get.clone()));
        assert!(parses::<JobCancel>(get));
    }

    #[test]
    fn resource_actions_have_separate_strict_shapes() {
        assert!(parses::<Resource>(
            json!({"action":"get","resource_ref":"r"})
        ));
        assert!(!parses::<Resource>(
            json!({"action":"get","resource_ref":"r","claim_id":"c"})
        ));
        assert!(!parses::<Resource>(
            json!({"action":"claim","resource_ref":"r","purpose":"work"})
        ));
        assert!(parses::<Resource>(
            json!({"action":"declare","resource_ref":"r","declaration":{"operation":"set","worktree":"/w","scope":"src","purpose":"work","expires_at":"later"}})
        ));
        assert!(!parses::<Resource>(
            json!({"action":"declare","resource_ref":"r","declaration":{"operation":"remove","declaration_ref":"d","purpose":"x"}})
        ));
    }
    #[test]
    fn typed_nested_rules_and_cas_are_enforced() {
        assert!(parses::<Automation>(
            json!({"action":"create","session_ref":"s","rule":{"kind":"schedule","expression":"* * * * *","timezone":"UTC"},"request_key":"k"})
        ));
        assert!(!parses::<Automation>(
            json!({"action":"create","session_ref":"s","rule":{"kind":"schedule","expression":"* * * * *","timezone":"UTC","instructions":"x"},"request_key":"k"})
        ));
        assert!(!parses::<Configure>(
            json!({"action":"set","target":{"type":"node","node_ref":"n"},"key":"k","value":true})
        ));
    }

    #[test]
    fn attachments_are_typed_on_create_session_delivery_and_public_envelope() {
        let peer = json!({"hostId":"node","harness":"chatgpt","nativeSessionId":"native"});
        let tools = definitions(FLAT);
        for (tool, mut args) in [
            (
                "session_create",
                json!({"instance_ref":"i","prompt":"","request_key":"k"}),
            ),
            (
                "deliver_message",
                json!({"session_ref":"s","message":"","mode":"queue","request_key":"k"}),
            ),
            (
                "deliver_envelope",
                json!({"target":peer,"sender":peer,"inputId":"k","message":""}),
            ),
        ] {
            args["attachments"] =
                json!([{"name":"file","mime_type":"text/plain","data_base64":"YQ=="}]);
            let schema = &tools
                .iter()
                .find(|definition| definition.name == tool)
                .unwrap()
                .input_schema;
            let validator = jsonschema::validator_for(schema).unwrap();
            assert!(validator.is_valid(&args));
            assert_eq!(dispatch(tool, args.clone()).unwrap().access, Access::Mutate);
            args["attachments"][0]["path"] = json!("/local/file");
            assert!(!validator.is_valid(&args));
            assert!(dispatch(tool, args).is_err());
        }
    }

    #[test]
    fn exact_delivery_envelope_is_typed_and_uses_input_id_as_request_key() {
        let input = json!({
            "target": {"hostId":"roomhacker-server-100","harness":"opencode","nativeSessionId":"native-target"},
            "sender": {"hostId":"server-44","harness":"codex","nativeSessionId":"native-sender"},
            "inputId":"stable-input-1",
            "message":"bounded work delta"
        });
        let parsed = dispatch("deliver_envelope", input.clone()).expect("exact envelope dispatches");
        assert_eq!(parsed.access, Access::Mutate);
        match parsed.request {
            Request::Deliver(Deliver::Envelope {
                target,
                sender,
                input_id,
                message,
                attachments,
                ..
            }) => {
                assert_eq!(target.host_id, "roomhacker-server-100");
                assert_eq!(target.harness, "opencode");
                assert_eq!(target.native_session_id, "native-target");
                assert_eq!(sender.host_id, "server-44");
                assert_eq!(input_id, "stable-input-1");
                assert_eq!(message, "bounded work delta");
                assert!(attachments.is_none());
            }
            other => panic!("unexpected request: {other:?}"),
        }

        let schema = &definitions(FLAT)
            .into_iter()
            .find(|tool| tool.name == "deliver_envelope")
            .unwrap()
            .input_schema;
        assert!(jsonschema::validator_for(schema).unwrap().is_valid(&input));
        assert!(matches!(
            dispatch(
                "deliver",
                json!({"target": input["target"], "sender": input["sender"], "inputId":"stable-input-1"})
            ),
            Err(DispatchError::InvalidInput(_))
        ));
    }

    #[test]
    fn flat_discovery_and_dispatch_use_one_tool_per_verb() {
        let tools = discovery();
        let node = definitions(FLAT)
            .into_iter()
            .find(|tool| tool.name == "discover_nodes")
            .expect("flat discover_nodes tool still answers");
        assert_eq!(node.input_schema["type"], "object");
        assert!(node.input_schema.get("action").is_none());
        assert!(node.input_schema.get("oneOf").is_none());
        assert!(dispatch("discover_nodes", json!({})).is_ok());
        assert_eq!(
            dispatch("discover_nodes", json!({})).unwrap().request,
            dispatch("discover", json!({"action":"nodes"}))
                .unwrap()
                .request
        );
        assert!(dispatch("discover_nodes", json!({"action":"nodes"})).is_err());
        assert!(tools.iter().all(|tool| tool.name != "discover"));
    }
