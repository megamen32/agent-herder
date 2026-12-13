#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_documented_method_is_discoverable_and_routable() {
        use herder::adapters::ahap_contract::{by_name, METHODS};
        let doc = include_str!("../../../../../docs/external-adapter-protocol.md");
        let table = doc
            .split_once("## Methods (HarnessAdapter)")
            .unwrap()
            .1
            .split_once("## Events")
            .unwrap()
            .0;
        let mut seen = HashSet::new();
        for row in table.lines().filter(|l| l.starts_with("| `")) {
            let cols: Vec<_> = row.split('|').map(str::trim).collect();
            let name = cols[1].trim_matches('`');
            assert!(seen.insert(name));
            let spec = by_name(name).unwrap();
            assert_eq!(
                tool_names(&[name.into()]),
                ["ahap_list_adapters", spec.tool]
            );
            assert_eq!(method(spec.tool), Some(name));
            assert_eq!(
                input_schema(spec.tool)["properties"]["instance_id"]["type"],
                "string"
            );
            assert_eq!(
                spec.requirement == herder::adapters::ahap_contract::Requirement::Required,
                cols[4] == "R"
            );
            assert_eq!(
                spec.effect,
                match cols[5] {
                    "read" => herder::adapters::ahap_contract::Effect::Read,
                    "once" => herder::adapters::ahap_contract::Effect::Mutation,
                    "local" => herder::adapters::ahap_contract::Effect::Connection,
                    _ => panic!("{row}"),
                }
            );
        }
        assert_eq!(seen.len(), METHODS.len());
        let schema = input_schema("ahap_send_message");
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(!validator.is_valid(&json!({"instance_id":"a","id":"s","options":{}})));
        assert!(
            validator.is_valid(&json!({"instance_id":"a","id":"s","options":{"message":"hello"}}))
        );
    }

    #[test]
    fn config_validation() {
        assert!(parse_config(r#"{"adapters":[]}"#).is_ok());
        assert!(parse_config(
            r#"{"adapters":[{"instance_id":"a","harness":"h","executable":"relative","cwd":"/"}]}"#
        )
        .is_err());
        assert!(parse_config(r#"{"adapters":[{"instance_id":"a","harness":"h","executable":"/x","cwd":"/"},{"instance_id":"a","harness":"h","executable":"/x","cwd":"/"}]}"#).is_err());
    }

    #[test]
    fn calls_and_capabilities() {
        for (tool, operation) in [
            ("ahap_stop_turn", "stopTurn"),
            ("ahap_respond_permission", "respondPermission"),
            ("ahap_get_permission_state", "getPermissionState"),
            ("ahap_change_model", "changeModel"),
            ("ahap_list_active_sessions", "listActiveSessions"),
        ] {
            assert_eq!(method(tool), Some(operation));
            assert_eq!(
                tool_names(&[operation.into()]),
                vec!["ahap_list_adapters", tool]
            );
        }
        assert_eq!(method("ahap_get_messages"), Some("getSessionMessages"));
        assert_eq!(method("ahap_unknown"), None);
        let names = tool_names(&["getSessionMessages".into()]);
        assert_eq!(names, vec!["ahap_list_adapters", "ahap_get_messages"]);
        let (id, params) = call_args(&json!({"instance_id":"a","id":"s","limit":3})).unwrap();
        assert_eq!(id, "a");
        assert_eq!(params, json!({"id":"s","limit":3}));
        assert!(call_args(&json!({})).is_err());
    }

    #[test]
    fn tool_results() {
        assert_eq!(tool_result(Ok(json!({"ok":true})))["isError"], false);
        let result = tool_result(Err("OutcomeUnknown: do not retry".into()));
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("OutcomeUnknown"));
    }

    #[test]
    fn protocol_negotiation() {
        assert_eq!(protocol_version(Some("2024-11-05")), "2024-11-05");
        assert_eq!(protocol_version(Some("unknown")), "2025-03-26");
    }
}
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
};

pub fn protocol_version(requested: Option<&str>) -> &str {
    match requested {
        Some(version @ ("2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25")) => version,
        _ => "2025-03-26",
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub adapters: Vec<Adapter>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adapter {
    pub instance_id: String,
    pub harness: String,
    pub executable: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: PathBuf,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

pub fn parse_config(input: &str) -> Result<Config, String> {
    let config: Config = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let mut ids = HashSet::new();
    for a in &config.adapters {
        if a.instance_id.is_empty()
            || a.harness.is_empty()
            || !a.executable.is_absolute()
            || !a.cwd.is_absolute()
            || !ids.insert(&a.instance_id)
        {
            return Err("invalid adapter: instance IDs must be unique and nonempty; harness and absolute executable/cwd are required".into());
        }
    }
    Ok(config)
}

use herder::adapters::ahap_contract::METHODS;
pub fn method(name: &str) -> Option<&'static str> {
    herder::adapters::ahap_contract::by_tool(name).map(|spec| spec.name)
}

pub fn input_schema(tool: &str) -> Value {
    let Some(spec) = herder::adapters::ahap_contract::by_tool(tool) else {
        return json!({"type":"object","properties":{}});
    };
    let mut schema = spec.params_schema();
    schema["properties"]["instance_id"] =
        json!({"type":"string","minLength":1,"description":"Configured adapter instance"});
    schema
        .as_object_mut()
        .unwrap()
        .entry("required")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .unwrap()
        .push(json!("instance_id"));
    schema
}

pub fn tool_names(methods: &[String]) -> Vec<&'static str> {
    std::iter::once("ahap_list_adapters")
        .chain(
            herder::adapters::ahap_contract::METHODS
                .iter()
                .filter(|spec| methods.iter().any(|x| x == spec.name))
                .map(|spec| spec.tool),
        )
        .collect()
}

pub fn call_args(args: &Value) -> Result<(String, Value), String> {
    let mut params = args
        .as_object()
        .cloned()
        .ok_or("arguments must be an object")?;
    let id = params
        .remove("instance_id")
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|v| !v.is_empty())
        .ok_or("instance_id is required")?;
    Ok((id, Value::Object(params)))
}

pub fn tool_result(result: Result<Value, String>) -> Value {
    match result {
        Ok(value) => json!({"content":[{"type":"text","text":value.to_string()}],"isError":false}),
        Err(error) => json!({"content":[{"type":"text","text":error}],"isError":true}),
    }
}
