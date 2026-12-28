//! Test-only: the arguments a fake bezbrowser receives are checked against the real tool schemas (`inputSchema` of the
//! installed bezbrowser, kept in `tests/fixtures/bezbrowser/tool-schemas.json` with its version). A fake that accepts
//! anything let `scope: {tabId, browserId}` through, while the real tool refused it and every new tab lost its script.
use serde_json::Value;
use std::{collections::HashMap, sync::OnceLock};

const SCHEMAS: &str = include_str!("../../../tests/fixtures/bezbrowser/tool-schemas.json");

fn validators() -> &'static HashMap<String, jsonschema::Validator> {
    static VALIDATORS: OnceLock<HashMap<String, jsonschema::Validator>> = OnceLock::new();
    VALIDATORS.get_or_init(|| {
        let file: Value = serde_json::from_str(SCHEMAS).expect("the schema file is JSON");
        file["tools"].as_object().expect("tools").iter().map(|(name, schema)| {
            (name.clone(), jsonschema::validator_for(schema).unwrap_or_else(|error| panic!("{name}: {error}")))
        }).collect()
    })
}

/// The problems of `args` against the schema of `tool`; empty for a tool the file does not know.
pub(crate) fn problems(tool: &str, args: &Value) -> Vec<String> {
    validators().get(tool).map_or_else(Vec::new, |validator| validator.iter_errors(args).map(|error| format!("{error} at {}", error.instance_path())).collect())
}

/// Panics, naming the tool and the problems, when the real tool would refuse these arguments.
pub(crate) fn assert_valid(tool: &str, args: &Value) {
    let problems = problems(tool, args);
    assert!(problems.is_empty(), "the real {tool} refuses these arguments: {problems:?}\n{args}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn save(scope: Value) -> Value {
        json!({"name": "n", "code": "1", "matches": ["https://chatgpt.com/*"], "runAt": "document_start", "world": "MAIN", "scope": scope, "browserId": "b"})
    }

    #[test]
    fn a_scope_with_two_keys_is_refused_and_the_right_ones_are_not() {
        assert!(!problems("browser_script_save", &save(json!({"tabId": 41, "browserId": "b"}))).is_empty(), "the two-key scope of #978");
        assert!(problems("browser_script_save", &save(json!({"tabId": 41}))).is_empty());
        assert!(problems("browser_script_save", &save(json!({"leaseId": "lease"}))).is_empty());
        assert!(problems("a_tool_the_file_does_not_know", &json!({"x": 1})).is_empty());
    }
}
