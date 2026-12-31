use super::*;
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    fn parses<T: DeserializeOwned>(value: Value) -> bool {
        serde_json::from_value::<T>(value).is_ok()
    }

    fn sample_from_schema(schema: &Value, root: &Value) -> Value {
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            let target = root
                .pointer(reference.strip_prefix("#").unwrap_or(reference))
                .unwrap_or_else(|| panic!("missing schema reference {reference}"));
            return sample_from_schema(target, root);
        }
        if let Some(value) = schema.get("const") {
            return value.clone();
        }
        if let Some(values) = schema.get("enum").and_then(Value::as_array)
            && let Some(value) = values.iter().find(|value| !value.is_null())
        {
            return value.clone();
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(branches) = schema.get(key).and_then(Value::as_array) {
                for branch in branches {
                    let value = sample_from_schema(branch, root);
                    if !value.is_null() || branches.len() == 1 {
                        return value;
                    }
                }
            }
        }
        if schema.get("type").and_then(Value::as_str) == Some("object")
            || schema.get("properties").is_some()
        {
            let mut value = serde_json::Map::new();
            if let Some(required) = schema.get("required").and_then(Value::as_array) {
                for name in required.iter().filter_map(Value::as_str) {
                    let property = schema
                        .get("properties")
                        .and_then(|properties| properties.get(name))
                        .unwrap_or_else(|| panic!("missing schema property {name}"));
                    value.insert(name.to_owned(), sample_from_schema(property, root));
                }
            }
            return Value::Object(value);
        }
        match schema.get("type").and_then(Value::as_str) {
            Some("array") => {
                if schema
                    .get("minItems")
                    .and_then(Value::as_u64)
                    .is_some_and(|minimum| minimum > 0)
                {
                    let item = schema
                        .get("items")
                        .map(|items| sample_from_schema(items, root))
                        .unwrap_or(Value::Null);
                    Value::Array(vec![item])
                } else {
                    Value::Array(Vec::new())
                }
            }
            Some("boolean") => Value::Bool(false),
            Some("integer") | Some("number") => Value::from(1),
            Some("string") => Value::String("sample".into()),
            Some("null") => Value::Null,
            _ => Value::Object(serde_json::Map::new()),
        }
    }

    fn sample_arguments(tool: &ToolDefinition) -> Value {
        sample_from_schema(&tool.input_schema, &tool.input_schema)
    }

    fn source_files(path: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                source_files(&path, files);
            } else if matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("rs" | "ts" | "py" | "mjs" | "js")
            ) {
                files.push(path);
            }
        }
    }

#[path = "tests/flat_catalog_tests.rs"]
mod flat_catalog_tests;
#[path = "tests/hidden_tools_tests.rs"]
mod hidden_tools_tests;
#[path = "tests/guide_tools_tests.rs"]
mod guide_tools_tests;
#[path = "tests/typed_input_tests.rs"]
mod typed_input_tests;

#[test]
fn panel_permission_state_has_no_external_schema_or_dispatch_action() {
    let internal = json!({"action":"permission_state_for_panel","session_ref":"session:fixture",
        "instance_ref":"instance","host_id":"host","harness":"zcode","native_session_id":"native"});
    assert!(serde_json::from_value::<Session>(internal.clone()).is_err());
    assert!(serde_json::to_value(Session::PermissionStateForPanel {session_ref:"session:fixture".into(),
        instance_ref:"instance".into(),host_id:"host".into(),harness:"zcode".into(),native_session_id:"native".into()}).is_err());
    assert!(dispatch("session",internal.clone()).is_err());
    assert!(dispatch("session_permission_state_for_panel",internal).is_err());
    assert!(action_access("session","permission_state_for_panel").is_none());
    assert!(!legacy_schema("session").unwrap().to_string().contains("permission_state_for_panel"));
    assert!(!discovery().iter().any(|tool|tool.name.contains("permission_state_for_panel")
        ||tool.input_schema.to_string().contains("permission_state_for_panel")));
}

#[test]
fn panel_permission_reply_is_not_a_public_tool_or_serializable_action() {
    let internal=json!({"action":"permission_reply_for_panel","session_ref":"session:fixture",
        "instance_ref":"instance","host_id":"host","harness":"opencode","native_session_id":"native",
        "permission_id":"p","decision":"allow"});
    assert!(serde_json::from_value::<Session>(internal.clone()).is_err());
    assert!(serde_json::to_value(Session::PermissionReplyForPanel{session_ref:"session:fixture".into(),
        instance_ref:"instance".into(),host_id:"host".into(),harness:"opencode".into(),native_session_id:"native".into(),
        permission_id:"p".into(),decision:Some("allow".into()),detail_hash:Some("a".repeat(64))}).is_err());
    assert!(dispatch("session",internal.clone()).is_err());
    assert!(dispatch("session_permission_reply_for_panel",internal).is_err());
    assert!(action_access("session","permission_reply_for_panel").is_none());
    assert!(!legacy_schema("session").unwrap().to_string().contains("permission_reply_for_panel"));
    assert!(!discovery().iter().any(|tool|tool.name.contains("permission_reply_for_panel")
        ||tool.input_schema.to_string().contains("permission_reply_for_panel")));
}


#[test]
fn panel_rename_is_not_public_or_serializable() {
    let value=json!({"action":"rename_for_panel","session_ref":"s","instance_ref":"i","host_id":"h","harness":"opencode","native_session_id":"native","title":"new"});
    assert!(serde_json::from_value::<Session>(value.clone()).is_err());
    assert!(serde_json::to_value(Session::RenameForPanel{session_ref:"s".into(),instance_ref:"i".into(),host_id:"h".into(),harness:"opencode".into(),native_session_id:"native".into(),operation_id:None,expected_prior_title:None,title:None,prior_unknown_acknowledged:false}).is_err());
    assert!(dispatch("session",value.clone()).is_err());
    assert!(dispatch("session_rename_for_panel",value).is_err());
    assert!(action_access("session","rename_for_panel").is_none());
    assert!(!legacy_schema("session").unwrap().to_string().contains("rename_for_panel"));
}


#[test]
fn human_question_panel_listing_is_not_a_public_mcp_action() {
    assert!(serde_json::from_value::<HumanRequest>(json!({"action":"list_for_panel","instance_ref":"i","host_id":"h","harness":"opencode"})).is_err());
    assert!(serde_json::to_value(HumanRequest::ListForPanel{instance_ref:"i".into(),host_id:"h".into(),harness:"opencode".into()}).is_err());
    assert!(serde_json::to_value(HumanRequest::ClaudeListForPanel{instance_ref:"i".into(),host_id:"h".into(),harness:"claude".into()}).is_err());
    assert!(serde_json::to_value(HumanRequest::ClaudeAnswerForPanel{instance_ref:"i".into(),host_id:"h".into(),harness:"claude".into(),session_ref:"s".into(),native_session_id:"n".into(),id:"q".into(),answers:Default::default()}).is_err());
    let value=json!({"action":"codex_answer_for_panel","instance_ref":"i","host_id":"h","harness":"codex","session_ref":"s","native_session_id":"n","id":"q","answers":{"field":"A"}});
    assert!(serde_json::from_value::<HumanRequest>(value.clone()).is_err());
    assert!(dispatch("human_request",value.clone()).is_err());
    assert!(dispatch("human_request_codex_answer_for_panel",value).is_err());
    assert!(!legacy_schema("human_request").unwrap().to_string().contains("codex_answer_for_panel"));
    let owner=json!({"action":"answer_for_panel","instance_ref":"i","host_id":"h","harness":"chatgpt","session_ref":"s","native_session_id":"n","id":"q","answers":["Да"]});
    assert!(serde_json::from_value::<HumanRequest>(owner.clone()).is_err());
    assert!(dispatch("human_request",owner).is_err());
    assert!(!legacy_schema("human_request").unwrap().to_string().contains("answer_for_panel"));
}

#[test]
fn a_question_may_offer_options_and_leave_out_its_own_session() {
    let plain=json!({"action":"create","question":"Продолжить?","request_key":"k"});
    assert!(matches!(serde_json::from_value::<HumanRequest>(plain).unwrap(),
        HumanRequest::Create{session_ref:None,options:None,multi:None,allow_free_text:None,..}));
    let offered=json!({"action":"create","session_ref":"s","question":"Какой цвет?","request_key":"k",
        "options":["Синий",{"label":"Красный","description":"ярче"}],"multi":false,"allow_free_text":false});
    let HumanRequest::Create{options:Some(options),allow_free_text:Some(false),..}=serde_json::from_value::<HumanRequest>(offered).unwrap()
        else {panic!("options are kept")};
    assert_eq!(options.len(),2);
    let schema=legacy_schema("human_request").unwrap().to_string();
    assert!(schema.contains("allow_free_text")&&schema.contains("options"));
}
