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
    let aliases: Vec<_> = accounts.clone();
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
            row["name"] = json!(titled(name, alias, &aliases));
            row["modelID"] = if models.accounts[*alias][logical].starts_with("key-") {
                json!(id)
            } else {
                json!(format!("{target}/{id}"))
            };
            wanted.push((format!("{alias}/{key}"), Some(row)));
        }
    }
    let gone = current
        .iter()
        .filter(|(key, row)| made(key, row) && !wanted.iter().any(|(kept, _)| kept == *key))
        .map(|(key, _)| (key.clone(), None));
    wanted.extend(gone);
    Ok(wanted)
}
