//! Provider and local worktree synchronization.
use super::*;

pub(super) fn exclude_written(tree: &Path, paths: &[&str]) -> io::Result<()> {
    if paths.is_empty() || !tree.join(".git").exists() {
        return Ok(());
    }
    let output = Command::new("git")
        .current_dir(tree)
        .args(["rev-parse", "--git-common-dir"])
        .output()?;
    if !output.status.success() {
        return Err(invalid());
    }
    let common = PathBuf::from(
        std::str::from_utf8(&output.stdout)
            .map_err(|_| invalid())?
            .trim(),
    );
    let common = if common.is_absolute() {
        common
    } else {
        tree.join(common)
    };
    let exclude = common.join("info/exclude");
    let old = exclude
        .try_exists()?
        .then(|| fs::read_to_string(&exclude))
        .transpose()?;
    let additions = paths
        .iter()
        .copied()
        .filter(|path| {
            !old.as_deref()
                .unwrap_or_default()
                .lines()
                .any(|line| line == *path)
        })
        .collect::<Vec<_>>();
    if additions.is_empty() {
        return Ok(());
    }
    let mut new = old.clone().unwrap_or_default();
    if !new.is_empty() && !new.ends_with('\n') {
        new.push('\n');
    }
    for path in additions {
        new.push_str(path);
        new.push('\n');
    }
    replace(&exclude, old.as_deref(), &new)
}
pub(super) fn tracked(file: &Path) -> io::Result<bool> {
    let relative = Path::new(".opencode/opencode.jsonc");
    let output = Command::new("git")
        .current_dir(file.parent().and_then(Path::parent).ok_or_else(invalid)?)
        .args([
            "ls-files",
            "--error-unmatch",
            "--",
            relative.to_str().ok_or_else(invalid)?,
        ])
        .output()?;
    if output.status.success() {
        Ok(true)
    } else if output.status.code() == Some(1) {
        Ok(false)
    } else {
        Err(invalid())
    }
}
/// Brings the rows of the accounts into the common settings and returns these.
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
    let plain = |s: &String| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    for (alias, map) in &models.accounts {
        for (provider, _) in map.iter().filter(|(provider, prefix)| {
            let target = models
                .account_providers
                .get(alias)
                .and_then(|map| map.get(*provider))
                .unwrap_or(provider);
            ![alias, provider, prefix, target].into_iter().all(plain)
                || !config["providers"][target.as_str()]["models"].is_object()
        }) {
            problems.push(format!("{alias}: провайдер {provider} не настроен"));
        }
    }
    let served: BTreeSet<_> = models
        .accounts
        .iter()
        .filter(|(alias, map)| {
            plain(alias)
                && map
                    .iter()
                    .all(|(provider, prefix)| plain(provider) && plain(prefix))
        })
        .flat_map(|(_, map)| map.keys())
        .collect();
    for provider in served {
        let Some(target) = providers
            .object_value(provider)
            .and_then(|provider| provider.object_value("models"))
        else {
            continue;
        };
        for (key, row) in rows(models, provider, &config["providers"][provider])? {
            match row {
                Some(row) => put(&target, &key, &row),
                None => target.get(&key).into_iter().for_each(|prop| prop.remove()),
            }
        }
    }
    let explicit: BTreeSet<_> = models
        .account_providers
        .values()
        .flat_map(|map| map.iter())
        .filter_map(|(logical, target)| {
            (logical != target).then_some((logical.as_str(), target.as_str()))
        })
        .collect();
    for (logical, provider) in explicit {
        let Some(target) = providers
            .object_value(provider)
            .and_then(|provider| provider.object_value("models"))
        else {
            problems.push(format!("{logical}: провайдер {provider} не настроен"));
            continue;
        };
        for (key, row) in
            provider_rows::rows(models, logical, provider, &config["providers"][provider])?
        {
            match row {
                Some(row) => put(&target, &key, &row),
                None => target.get(&key).into_iter().for_each(|prop| prop.remove()),
            }
        }
    }
    if replace(global, Some(&text), &root.to_string()).is_err() {
        problems.push("Не удалось записать общие настройки OpenCode".into());
    }
    root.to_serde_value().ok_or_else(invalid)
}
/// The folders to look after, each with all projects whose rules hold there:
/// those of the projects, then all others people open in OpenCode.
pub(super) fn places(
    models: &WorkerModels,
    known: &Value,
    folders: &[String],
    paths: impl Fn(&str) -> Vec<PathBuf>,
) -> Vec<(Vec<String>, Option<String>)> {
    let own: Vec<_> = models
        .projects
        .iter()
        .map(|(topic, project)| {
            let folder = project
                .folder
                .as_deref()
                .or_else(|| known[topic]["folder"].as_str());
            let others = folder
                .map(|folder| allowed::owners(models, &paths(folder)))
                .unwrap_or_default();
            let topics = [topic.clone()]
                .into_iter()
                .chain(others.into_iter().filter(|other| other != topic));
            (topics.collect(), folder.map(str::to_owned))
        })
        .collect();
    let others: Vec<_> = folders
        .iter()
        .filter(|folder| {
            !own.iter()
                .any(|(_, known): &(Vec<String>, _)| known.as_ref() == Some(*folder))
        })
        .map(|folder| {
            (
                allowed::owners(models, &paths(folder)),
                Some(folder.clone()),
            )
        })
        .collect();
    [own, others].concat()
}
#[cfg(test)]
pub(super) fn sync(global: &Path, models: &WorkerModels, known: &Value) -> Option<String> {
    sync_folders(global, models, known, &[])
}
pub(super) fn sync_folders(
    global: &Path,
    models: &WorkerModels,
    known: &Value,
    folders: &[String],
) -> Option<String> {
    if models.accounts.is_empty() {
        return None;
    }
    let mut problems = vec![];
    let Ok(config) = providers(global, models, &mut problems) else {
        // Without the common settings the projects keep what they have.
        problems.push("Не удалось прочитать общие настройки OpenCode".into());
        return Some(problems.join("; "));
    };
    for (topics, folder) in &places(models, known, folders, allowed::paths) {
        let topic = topics.join(", ");
        let pin = hidden(models, topics, &config);
        let pin = pin.as_ref();
        let Some(folder) = folder.as_deref().map(Path::new).filter(|p| p.is_dir()) else {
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
        if !needs_sync(pin, has_marker) {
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
            if !needs_sync(pin, has_marker) {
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
                    let reason = local_error_reason(err.kind());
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
                let reason = exclude_error_reason(err.kind());
                problems.push(format!(
                    "{topic} ({}): настройки OpenCode обновлены, {reason}",
                    tree.display()
                ));
            }
        }
    }
    (!problems.is_empty()).then(|| problems.join("; "))
}
