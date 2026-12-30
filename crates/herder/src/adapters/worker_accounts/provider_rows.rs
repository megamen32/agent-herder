//! OpenCode rows for accounts with distinct provider keys.
use super::*;

pub(super) fn rows(
    models: &WorkerModels,
    logical: &str,
    target: &str,
    base: &Value,
) -> io::Result<Vec<(String, Option<Value>)>> {
    let current = base["models"].as_object().ok_or_else(invalid)?;
    if current.values().any(|row| !row.is_object()) {
        return Err(invalid());
    }
    let accounts: Vec<_> = models
        .accounts
        .iter()
        .filter_map(|(alias, map)| {
            (map.contains_key(logical)
                && models
                    .account_providers
                    .get(alias)
                    .and_then(|providers| providers.get(logical))
                    .is_some_and(|provider| provider == target))
            .then_some(alias.as_str())
        })
        .collect();
    let made = |key: &str, row: &Value| {
        key.split_once('/').is_some_and(|(alias, _)| {
            accounts.contains(&alias)
                && row["name"]
                    .as_str()
                    .is_some_and(|name| name.ends_with(&format!(" · {alias}")))
        })
    };
    let mut wanted = Vec::new();
    for (key, row) in current.iter().filter(|(key, row)| !made(key, row)) {
        let id = row["modelID"].as_str().unwrap_or(key);
        let id = id.strip_prefix(&format!("{target}/")).unwrap_or(id);
        let name = row["name"].as_str().unwrap_or(key);
        for alias in &accounts {
            let mut row = row.clone();
            row["name"] = json!(titled(name, alias, &accounts));
            row["modelID"] = json!(id);
            wanted.push((format!("{alias}/{key}"), Some(row)));
        }
    }
    let gone: Vec<_> = current
        .iter()
        .filter(|(key, row)| made(key, row) && !wanted.iter().any(|(kept, _)| kept == *key))
        .map(|(key, _)| (key.clone(), None))
        .collect();
    wanted.extend(gone);
    Ok(wanted)
}

#[test]
fn account_provider_keys_get_separate_model_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let global = tmp.path().join("global.jsonc");
    fs::write(&global, r#"{"providers":{
        "glm":{"models":{"flash":{"name":"GLM Flash","modelID":"flash"}}},
        "glm-herder-one":{"models":{"flash":{"name":"GLM Flash","modelID":"flash"}}},
        "glm-herder-two":{"models":{"flash":{"name":"GLM Flash","modelID":"flash"}}}
    }}"#).unwrap();
    let models: WorkerModels = serde_json::from_value(json!({
        "accounts": {"one": {"glm": "key-one"}, "two": {"glm": "key-two"}},
        "accountProviders": {"one": {"glm": "glm-herder-one"}, "two": {"glm": "glm-herder-two"}},
    })).unwrap();
    assert!(sync(&global, &models, &Value::Null).is_none());
    let value = |path: &Path| parse(&fs::read_to_string(path).unwrap()).unwrap().to_serde_value().unwrap();
    let first: Value = value(&global);
    let ids = |provider: &str| -> Vec<(String, String, String)> {
        first["providers"][provider]["models"].as_object().unwrap().iter()
            .map(|(key, row)| (key.clone(), row["name"].as_str().unwrap().to_owned(), row["modelID"].as_str().unwrap_or_default().to_owned())).collect()
    };
    let row = |key: &str, name: &str| (key.to_owned(), name.to_owned(), "flash".to_owned());
    assert_eq!(ids("glm"), [row("flash", "GLM Flash")], "the shared login stays as it is");
    assert!(ids("glm-herder-one").contains(&row("one/flash", "GLM Flash · one")));
    assert!(!ids("glm-herder-one").iter().any(|(key, _, _)| key.starts_with("two/")));
    assert!(ids("glm-herder-two").contains(&row("two/flash", "GLM Flash · two")));
    assert!(sync(&global, &models, &Value::Null).is_none());
    assert_eq!(value(&global), first, "a second pass changes nothing");
}
