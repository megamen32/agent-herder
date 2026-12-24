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
#[path = "tests/legacy_dispatch_tests.rs"]
mod legacy_dispatch_tests;
#[path = "tests/typed_input_tests.rs"]
mod typed_input_tests;
