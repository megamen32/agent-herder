//! Account decisions.
use super::*;

/// How herder calls a model of an account, without the names of other accounts.
pub(super) fn titled(name: &str, alias: &str, known: &[&str]) -> String {
    let bare = known
        .iter()
        .find_map(|known| name.strip_suffix(&format!(" · {known}")))
        .unwrap_or(name);
    format!("{bare} · {alias}")
}

/// The rows of one provider that follow from the accounts: a plain row runs on
/// the usual account and says so, `<account>/<row>` on another one. `None`
/// removes a row that herder made for an account it no longer knows.
pub(super) fn rows(
    models: &WorkerModels,
    provider: &str,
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
            map.get(provider)
                .filter(|_| {
                    models
                        .account_providers
                        .get(alias)
                        .and_then(|providers| providers.get(provider))
                        .is_none_or(|target| target == provider)
                })
                .map(|prefix| (alias.as_str(), prefix.as_str()))
        })
        .collect();
    let aliases: Vec<_> = accounts.iter().map(|(alias, _)| *alias).collect();
    let owners: Vec<_> = accounts
        .iter()
        .map(|(_, prefix)| *prefix)
        .chain(["main"])
        .collect();
    let usual = pick::plain(models, provider);
    let made = |key: &str, row: &Value| {
        key.split_once('/').is_some_and(|(alias, _)| {
            row["name"]
                .as_str()
                .is_some_and(|name| name.ends_with(&format!(" · {alias}")))
        })
    };
    let mut wanted: Vec<(String, Option<Value>)> = Vec::new();
    for (key, row) in current.iter().filter(|(key, row)| !made(key, row)) {
        let id = row["modelID"].as_str().unwrap_or(key);
        let id = match id.split_once('/') {
            None => id,
            Some((owner, id)) if owners.contains(&owner) => id,
            Some(_) => continue,
        };
        let name = row["name"].as_str().unwrap_or(key);
        for (alias, prefix) in &accounts {
            let mut row = row.clone();
            row["name"] = json!(titled(name, alias, &aliases));
            row["modelID"] = json!(format!("{prefix}/{id}"));
            let key = if usual == Some(*alias) {
                key.clone()
            } else {
                format!("{alias}/{key}")
            };
            wanted.push((key, Some(row)));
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

/// What the settings of a project add: rows of accounts it does not take are
/// switched off, and if the usual model is one of them, the same model on an
/// account it takes stands in.
pub(super) fn hidden(models: &WorkerModels, topics: &[String], config: &Value) -> Option<Value> {
    let served: BTreeSet<_> = models
        .accounts
        .values()
        .flat_map(|map| map.keys())
        .chain(
            models
                .account_providers
                .values()
                .flat_map(|map| map.values()),
        )
        .collect();
    let refused = |model: &str| {
        topics
            .iter()
            .any(|topic| allowed::refused_model(models, topic, model))
    };
    let mut tree = json!({});
    for provider in served {
        let keys = config["providers"][provider]["models"]
            .as_object()
            .into_iter()
            .flat_map(|rows| rows.keys());
        for key in keys.filter(|key| refused(&format!("{provider}/{key}"))) {
            tree["providers"][provider]["models"][key] = json!({"disabled": true});
        }
    }
    if let Some(usual) = config["model"].as_str().filter(|model| refused(model))
        && let Some(other) = pick::every(models, usual)
            .into_iter()
            .find(|id| !refused(id))
    {
        tree["model"] = json!(other);
    }
    (tree != json!({})).then_some(tree)
}

pub(super) fn needs_sync(pin: Option<&Value>, marker_exists: bool) -> bool {
    pin.is_some() || marker_exists
}

pub(super) fn local_error_reason(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::PermissionDenied => "нет доступа",
        io::ErrorKind::Other | io::ErrorKind::InvalidData => "проверьте формат JSONC",
        _ => "ошибка чтения или записи",
    }
}

pub(super) fn exclude_error_reason(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::PermissionDenied => "нет доступа к исключениям Git",
        _ => "не удалось обновить исключения Git",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_sync_table() {
        let pin = Value::Null;
        for (has_pin, marker, expected) in [
            (false, false, false),
            (false, true, true),
            (true, false, true),
            (true, true, true),
        ] {
            assert_eq!(needs_sync(has_pin.then_some(&pin), marker), expected);
        }
    }

    #[test]
    fn local_error_reason_table() {
        for (kind, expected) in [
            (io::ErrorKind::PermissionDenied, "нет доступа"),
            (io::ErrorKind::Other, "проверьте формат JSONC"),
            (io::ErrorKind::InvalidData, "проверьте формат JSONC"),
            (io::ErrorKind::NotFound, "ошибка чтения или записи"),
        ] {
            assert_eq!(local_error_reason(kind), expected);
        }
    }

    #[test]
    fn exclude_error_reason_table() {
        for (kind, expected) in [
            (
                io::ErrorKind::PermissionDenied,
                "нет доступа к исключениям Git",
            ),
            (
                io::ErrorKind::NotFound,
                "не удалось обновить исключения Git",
            ),
            (io::ErrorKind::Other, "не удалось обновить исключения Git"),
        ] {
            assert_eq!(exclude_error_reason(kind), expected);
        }
    }
}
