//! Synchronize account-specific provider pins into OpenCode configurations.
use super::*;

pub(super) fn providers(
    global: &Path,
    models: &WorkerModels,
    problems: &mut Vec<String>,
) -> io::Result<Value> {
    let text = fs::read_to_string(global)?;
    let root = parse(&text)?;
    let config = root.to_serde_value().ok_or_else(invalid)?;
    let providers = root
        .object_value()
        .and_then(|o| o.object_value("providers"))
        .ok_or_else(invalid)?;
    let mut pins = json!({});
    for (alias, map) in &models.accounts {
        for (provider, prefix) in map {
            let valid = decide::valid_provider_account(alias, provider, prefix);
            let known = models
                .accounts
                .values()
                .filter_map(|accounts| accounts.get(provider).map(String::as_str))
                .chain(std::iter::once("main"))
                .collect::<Vec<_>>();
            let Some(pin) = pinned(&config["providers"][provider], alias, prefix, &known)
                .ok()
                .filter(|_| valid)
            else {
                problems.push(format!("{alias}: провайдер {provider} не настроен"));
                continue;
            };
            put(&providers, &format!("{provider}-herder-{alias}"), &pin);
            pins[alias][provider] = parse(&override_text("{}", provider, &pin)?)?
                .to_serde_value()
                .ok_or_else(invalid)?["providers"][provider]
                .clone();
        }
    }
    if replace(global, Some(&text), &root.to_string()).is_err() {
        problems.push("Не удалось записать общие настройки OpenCode".into());
    }
    Ok(pins)
}
pub(super) fn sync(global: &Path, models: &WorkerModels, known: &Value) -> Option<String> {
    if models.accounts.is_empty() {
        return None;
    }
    let mut problems = vec![];
    let pins = providers(global, models, &mut problems).unwrap_or_else(|_| {
        problems.push("Не удалось прочитать общие настройки OpenCode".into());
        Value::Null
    });
    for (topic, project) in &models.projects {
        let pin = match project.account.as_deref() {
            Some(alias) => match pins.get(alias) {
                Some(pin) => Some(pin),
                None => {
                    problems.push(format!("{topic}: нет настроек OpenCode для {alias}"));
                    continue;
                }
            },
            None => None,
        };
        let folder = project
            .folder
            .as_deref()
            .or_else(|| known[topic]["folder"].as_str())
            .map(Path::new);
        let Some(folder) = folder.filter(|p| p.is_dir()) else {
            if pin.is_some() {
                problems.push(format!("{topic}: папка проекта не найдена"));
            }
            continue;
        };
        let marker = folder.join(LOCAL).with_extension("jsonc.herder-pins");
        let has_marker = match marker.try_exists() {
            Ok(exists) => exists,
            Err(_) => {
                problems.push(format!(
                    "{topic} ({}): не удалось проверить настройки OpenCode",
                    folder.display()
                ));
                continue;
            }
        };
        if !decide::needs_sync(pin, has_marker) {
            continue;
        }
        let trees = worktrees(folder).unwrap_or_else(|_| {
            problems.push(format!(
                "{topic}: не удалось получить список рабочих деревьев Git"
            ));
            vec![folder.to_owned()]
        });
        for tree in trees {
            let local_file = tree.join(LOCAL);
            let tree_marker = local_file.with_extension("jsonc.herder-pins");
            let has_marker = match tree_marker.try_exists() {
                Ok(exists) => exists,
                Err(_) => {
                    problems.push(format!(
                        "{topic} ({}): не удалось проверить настройки OpenCode",
                        tree.display()
                    ));
                    continue;
                }
            };
            if !decide::needs_sync(pin, has_marker) {
                continue;
            }
            if tree.join(".git").exists() {
                match tracked(&local_file) {
                    Ok(true) => {
                        problems.push(format!(
                            "{topic} ({}): .opencode/opencode.jsonc отслеживается Git, настройки не изменены",
                            tree.display()
                        ));
                        continue;
                    }
                    Ok(false) => {}
                    Err(_) => {
                        problems.push(format!(
                            "{topic} ({}): не удалось проверить .opencode/opencode.jsonc в Git",
                            tree.display()
                        ));
                        continue;
                    }
                }
            }
            let written = match local(&local_file, pin) {
                Ok(written) => written,
                Err(err) => {
                    let reason = decide::local_error_reason(err.kind());
                    problems.push(format!(
                        "{topic} ({}): настройки OpenCode не обновлены, {reason}",
                        tree.display()
                    ));
                    continue;
                }
            };
            if tree.join(".git").exists()
                && let Err(err) = exclude_written(&tree, &written)
            {
                let reason = decide::exclude_error_reason(err.kind());
                problems.push(format!(
                    "{topic} ({}): настройки OpenCode обновлены, {reason}",
                    tree.display()
                ));
            }
        }
    }
    (!problems.is_empty()).then(|| problems.join("; "))
}
