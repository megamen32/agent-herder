//! Accounts in OpenCode: one provider whose model ids name the account. A row
//! means the same account in every folder; a project only hides rows.
use crate::application::{
    coordination::{
        channel_store::ChannelStore,
        hand_out::known_projects,
        worker_models::{Project, WorkerModels, allowed, file, pick},
    },
    router_quota::path,
};
use jsonc_parser::cst::{CstInputValue as Input, CstObject, CstRootNode};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

mod provider_rows;
mod worktrees;
pub(crate) use worktrees::decode_worktree_path;
use worktrees::worktrees;

const LOCAL: &str = ".opencode/opencode.jsonc";
fn invalid() -> io::Error {
    io::Error::other("неверный аккаунт или формат настроек OpenCode")
}
fn parse(text: &str) -> io::Result<CstRootNode> {
    CstRootNode::parse(text, &Default::default()).map_err(|_| invalid())
}
fn input(value: &Value) -> Input {
    match value {
        Value::Null => Input::Null,
        Value::Bool(b) => Input::Bool(*b),
        Value::Number(n) => Input::Number(n.to_string()),
        Value::String(s) => Input::String(s.clone()),
        Value::Array(a) => Input::Array(a.iter().map(input).collect()),
        Value::Object(o) => Input::Object(o.iter().map(|(k, v)| (k.clone(), input(v))).collect()),
    }
}
fn put(object: &CstObject, key: &str, value: &Value) {
    if let Some(prop) = object.get(key) {
        if prop.value().and_then(|v| v.to_serde_value()).as_ref() != Some(value) {
            prop.set_value(input(value));
        }
    } else {
        object.append(key, input(value));
    }
}
/// How herder calls a model of an account, without the names of other accounts.
fn titled(name: &str, alias: &str, known: &[&str]) -> String {
    let bare = known.iter().find_map(|known| name.strip_suffix(&format!(" · {known}"))).unwrap_or(name);
    format!("{bare} · {alias}")
}

/// The rows of one provider that follow from the accounts: a plain row runs on
/// the usual account and says so, `<account>/<row>` on another one. `None`
/// removes a row that herder made for an account it no longer knows.
fn rows(models: &WorkerModels, provider: &str, base: &Value) -> io::Result<Vec<(String, Option<Value>)>> {
    let current = base["models"].as_object().ok_or_else(invalid)?;
    if current.values().any(|row| !row.is_object()) {
        return Err(invalid());
    }
    let accounts: Vec<_> = models.accounts.iter().filter_map(|(alias, map)| {
        map.get(provider)
            .filter(|_| models.account_providers.get(alias).and_then(|providers| providers.get(provider))
                .is_none_or(|target| target == provider))
            .map(|prefix| (alias.as_str(), prefix.as_str()))
    }).collect();
    let aliases: Vec<_> = accounts.iter().map(|(alias, _)| *alias).collect();
    let owners: Vec<_> = accounts.iter().map(|(_, prefix)| *prefix).chain(["main"]).collect();
    let usual = pick::plain(models, provider);
    let made = |key: &str, row: &Value| key.split_once('/').is_some_and(|(alias, _)| {
        row["name"].as_str().is_some_and(|name| name.ends_with(&format!(" · {alias}")))
    });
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
            let key = if usual == Some(*alias) { key.clone() } else { format!("{alias}/{key}") };
            wanted.push((key, Some(row)));
        }
    }
    let gone: Vec<_> = current.iter()
        .filter(|(key, row)| made(key, row) && !wanted.iter().any(|(kept, _)| kept == *key))
        .map(|(key, _)| (key.clone(), None)).collect();
    wanted.extend(gone);
    Ok(wanted)
}

/// What the settings of a project add: rows of accounts it does not take are
/// switched off, and if the usual model is one of them, the same model on an
/// account it takes stands in.
fn hidden(models: &WorkerModels, topics: &[String], config: &Value) -> Option<Value> {
    let served: BTreeSet<_> = models.accounts.values().flat_map(|map| map.keys())
        .chain(models.account_providers.values().flat_map(|map| map.values()))
        .collect();
    let refused = |model: &str| topics.iter().any(|topic| allowed::refused_model(models, topic, model));
    let mut tree = json!({});
    for provider in served {
        let keys = config["providers"][provider]["models"].as_object().into_iter().flat_map(|rows| rows.keys());
        for key in keys.filter(|key| refused(&format!("{provider}/{key}"))) {
            tree["providers"][provider]["models"][key] = json!({"disabled": true});
        }
    }
    if let Some(usual) = config["model"].as_str().filter(|model| refused(model))
        && let Some(other) = pick::every(models, usual).into_iter().find(|id| !refused(id))
    {
        tree["model"] = json!(other);
    }
    (tree != json!({})).then_some(tree)
}

/// `tree` laid over the settings, everything else as it was.
fn overlay(object: &CstObject, tree: &Value) -> io::Result<()> {
    for (key, value) in tree.as_object().ok_or_else(invalid)? {
        match value {
            Value::Object(_) => overlay(&object.object_value_or_create(key).ok_or_else(invalid)?, value)?,
            _ => put(object, key, value),
        }
    }
    Ok(())
}
/// Takes back what `overlay` wrote, unless somebody changed it since.
fn withdraw(object: &CstObject, tree: &Value) {
    for (key, expected) in tree.as_object().into_iter().flatten() {
        let Some(prop) = object.get(key) else { continue };
        if expected.is_object() {
            let Some(inner) = object.object_value(key) else { continue };
            withdraw(&inner, expected);
            if inner.properties().is_empty() {
                prop.remove();
            }
        } else if prop.value().and_then(|v| v.to_serde_value()).as_ref() == Some(expected) {
            prop.remove();
        }
    }
}
fn edited(text: &str, edit: impl FnOnce(&CstObject) -> io::Result<()>) -> io::Result<String> {
    let root = parse(text)?;
    edit(&root.object_value().ok_or_else(invalid)?)?;
    Ok(root.to_string())
}
/// The tree a marker file remembers. Up to 29.12.2026 it held only providers.
fn remembered(state: &Value) -> Value {
    if state["pins"].is_object() { json!({"providers": state["pins"]}) } else { state["tree"].clone() }
}
fn replace(file: &Path, old: Option<&str>, new: &str) -> io::Result<()> {
    use std::io::Write;
    if old == Some(new) {
        return Ok(());
    }
    let dir = file.parent().ok_or_else(invalid)?;
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(new.as_bytes())?;
    if let Some(old) = old {
        if fs::read_to_string(file)? != old || file.is_symlink() {
            return Err(invalid());
        }
        let backup = file.with_extension("jsonc.herder.bak");
        if !backup.try_exists()? {
            let mut copy = tempfile::NamedTempFile::new_in(dir)?;
            copy.write_all(old.as_bytes())?;
            copy.persist_noclobber(backup).map_err(|e| e.error)?;
        }
        temp.persist(file).map_err(|e| e.error)?;
    } else {
        temp.persist_noclobber(file).map_err(|e| e.error)?;
    }
    Ok(())
}
// Keep only the public fields written here, never provider credentials.
fn local(file: &Path, tree: Option<&Value>) -> io::Result<Vec<&'static str>> {
    let marker = file.with_extension("jsonc.herder-pins");
    let read = |file: &Path| file.try_exists()?.then(|| fs::read_to_string(file)).transpose();
    let previous = read(&marker)?;
    if previous.is_none() && tree.is_none() {
        return Ok(Vec::new());
    }
    let state: Value = match previous.as_deref() {
        Some(raw) => serde_json::from_str(raw).map_err(|_| invalid())?,
        None => Value::Null,
    };
    let old = read(file)?;
    let had_backup = file.with_extension("jsonc.herder.bak").try_exists()?;
    let created = old.is_none() || state["created"] == true;
    let own = edited(old.as_deref().unwrap_or("{}"), |root| {
        withdraw(root, &remembered(&state));
        Ok(())
    })?;
    // Nothing of anybody else is left in the file herder made.
    let empty = created && own.split_whitespace().collect::<String>() == "{}";
    let Some(tree) = tree else {
        if empty && !file.is_symlink() {
            if old.is_some() {
                fs::remove_file(file)?;
            }
        } else if let Some(text) = old.as_deref() {
            replace(file, Some(text), &own)?;
        }
        fs::remove_file(marker)?;
        return Ok(Vec::new());
    };
    let new = edited(if empty { "{}" } else { &own }, |root| overlay(root, tree))?;
    let same = |text: &str| parse(text).ok().and_then(|root| root.to_serde_value());
    if old.as_deref().and_then(same) != same(&new) {
        replace(file, old.as_deref(), &new)?;
    }
    let mut written = vec![".opencode/opencode.jsonc.herder-pins"];
    if old.is_none() {
        written.push(LOCAL);
    } else if !had_backup || previous.is_some() {
        written.push(".opencode/opencode.jsonc.herder.bak");
    }
    replace(&marker, previous.as_deref(), &json!({"created":created,"tree":tree}).to_string())?;
    Ok(written)
}
fn exclude_written(tree: &Path, paths: &[&str]) -> io::Result<()> {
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
fn needs_sync(pin: Option<&Value>, marker_exists: bool) -> bool {
    pin.is_some() || marker_exists
}
fn tracked(file: &Path) -> io::Result<bool> {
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
fn providers(global: &Path, models: &WorkerModels, problems: &mut Vec<String>) -> io::Result<Value> {
    let text = fs::read_to_string(global)?;
    let root = parse(&text)?;
    let config = root.to_serde_value().ok_or_else(invalid)?;
    let providers = root
        .object_value()
        .and_then(|o| o.object_value("providers"))
        .ok_or_else(invalid)?;
    let plain = |s: &String| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    for (alias, map) in &models.accounts {
        for (provider, _) in map.iter().filter(|(provider, prefix)| {
            let target = models.account_providers.get(alias).and_then(|map| map.get(*provider)).unwrap_or(provider);
            ![alias, provider, prefix, target].into_iter().all(plain) || !config["providers"][target.as_str()]["models"].is_object()
        }) {
            problems.push(format!("{alias}: провайдер {provider} не настроен"));
        }
    }
    let served: BTreeSet<_> = models.accounts.iter()
        .filter(|(alias, map)| plain(alias) && map.iter().all(|(provider, prefix)| plain(provider) && plain(prefix)))
        .flat_map(|(_, map)| map.keys()).collect();
    for provider in served {
        let Some(target) = providers.object_value(provider).and_then(|provider| provider.object_value("models")) else {
            continue;
        };
        for (key, row) in rows(models, provider, &config["providers"][provider])? {
            match row {
                Some(row) => put(&target, &key, &row),
                None => target.get(&key).into_iter().for_each(|prop| prop.remove()),
            }
        }
    }
    let explicit: BTreeSet<_> = models.account_providers.values().flat_map(|map| map.iter())
        .filter_map(|(logical, target)| (logical != target).then_some((logical.as_str(), target.as_str())))
        .collect();
    for (logical, provider) in explicit {
        let Some(target) = providers.object_value(provider).and_then(|provider| provider.object_value("models")) else {
            problems.push(format!("{logical}: провайдер {provider} не настроен"));
            continue;
        };
        for (key, row) in provider_rows::rows(models, logical, provider, &config["providers"][provider])? {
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
fn places(models: &WorkerModels, known: &Value, folders: &[String], paths: impl Fn(&str) -> Vec<PathBuf>) -> Vec<(Vec<String>, Option<String>)> {
    let own: Vec<_> = models.projects.iter().map(|(topic, project)| {
        let folder = project.folder.as_deref().or_else(|| known[topic]["folder"].as_str());
        let others = folder.map(|folder| allowed::owners(models, &paths(folder))).unwrap_or_default();
        let topics = [topic.clone()].into_iter().chain(others.into_iter().filter(|other| other != topic));
        (topics.collect(), folder.map(str::to_owned))
    }).collect();
    let others: Vec<_> = folders.iter()
        .filter(|folder| !own.iter().any(|(_, known): &(Vec<String>, _)| known.as_ref() == Some(*folder)))
        .map(|folder| (allowed::owners(models, &paths(folder)), Some(folder.clone())))
        .collect();
    [own, others].concat()
}
#[cfg(test)]
fn sync(global: &Path, models: &WorkerModels, known: &Value) -> Option<String> {
    sync_folders(global, models, known, &[])
}
fn sync_folders(global: &Path, models: &WorkerModels, known: &Value, folders: &[String]) -> Option<String> {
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
                    let reason = match err.kind() {
                        io::ErrorKind::PermissionDenied => "нет доступа",
                        io::ErrorKind::Other | io::ErrorKind::InvalidData => {
                            "проверьте формат JSONC"
                        }
                        _ => "ошибка чтения или записи",
                    };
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
                let reason = match err.kind() {
                    io::ErrorKind::PermissionDenied => "нет доступа к исключениям Git",
                    _ => "не удалось обновить исключения Git",
                };
                problems.push(format!(
                    "{topic} ({}): настройки OpenCode обновлены, {reason}",
                    tree.display()
                ));
            }
        }
    }
    (!problems.is_empty()).then(|| problems.join("; "))
}
fn update(store: &ChannelStore, models: &WorkerModels) -> Option<String> {
    if models.accounts.is_empty() {
        return None;
    }
    let global =
        path("OPENCODE_CONFIG_DIR", ".config/opencode", "opencode.jsonc").unwrap_or_default();
    sync_folders(
        &global,
        models,
        &known_projects(store, models).unwrap_or_default(),
        &super::unfinished::project_folders(),
    )
}
pub fn initialize(store: &ChannelStore) -> io::Result<()> {
    let (models, error) = file::read(store);
    if let Some(problem) = error.or_else(|| update(store, &models)) {
        return Err(io::Error::other(problem));
    }
    Ok(())
}
pub fn refresh(store: &ChannelStore) -> Option<String> {
    let (models, error) = file::read(store);
    error.or_else(|| update(store, &models))
}
pub fn save(
    store: &ChannelStore,
    models: WorkerModels,
) -> io::Result<(WorkerModels, Option<String>)> {
    let (previous, _) = file::read(store);
    let models = file::write(store, models)?;
    // tidy drops a project when its rule was the last custom setting; its
    // files still have to be cleared.
    let mut pending = models.clone();
    for (topic, project) in previous.projects {
        pending.projects.entry(topic).or_insert(Project { folder: project.folder, ..Project::default() });
    }
    let problem = update(store, &pending);
    Ok((models, problem))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Account `a` is the usual one of provider `p`, `b` the other.
    fn two(topic: &str, folder: &Path, rule: Value) -> WorkerModels {
        let mut project = json!({"folder": folder.display().to_string()});
        project.as_object_mut().unwrap().extend(rule.as_object().unwrap().clone());
        serde_json::from_value(json!({"accounts":{"a":{"p":"one"},"b":{"p":"two"}},
            "accountPlaces":{"x/a":["oc/p"],"x/b":["codex"]},"projects":{topic:project}})).unwrap()
    }
    const COMMON: &str = r#"{"model":"p/g","providers":{"p":{"name":"GPT","models":{"g":{"modelID":"main/g"}}}}}"#;
    fn value(file: &Path) -> Value {
        parse(&fs::read_to_string(file).unwrap()).unwrap().to_serde_value().unwrap()
    }

    #[test]
    fn disabled_accounts_skip_missing_config_and_broken_files_are_isolated() {
        let tmp = tempfile::tempdir().unwrap();
        let global = tmp.path().join("global.jsonc");
        let mut models = WorkerModels::default();
        assert!(sync(&global, &models, &Value::Null).is_none());
        models.accounts = serde_json::from_value(json!({"a":{"p":"one"},"b":{"p":"two"}})).unwrap();
        models.account_places = [("x/a".into(), vec!["oc/p".into()])].into();
        for name in ["broken", "working"] {
            let folder = tmp.path().join(name);
            fs::create_dir_all(folder.join(".opencode")).unwrap();
            let project = models.projects.entry(name.into()).or_default();
            project.except_accounts = vec!["x/b".into()];
            project.folder = Some(folder.display().to_string());
        }
        assert!(
            sync(&global, &models, &Value::Null)
                .unwrap()
                .contains("общие настройки")
        );
        fs::write(&global, r#"{"providers":{"p":{"models":{"g":{}}}}}"#).unwrap();
        let broken = tmp.path().join("broken").join(LOCAL);
        fs::write(&broken, "{").unwrap();
        assert!(
            sync(&global, &models, &Value::Null)
                .unwrap()
                .contains("broken")
        );
        assert_eq!(fs::read_to_string(broken).unwrap(), "{");
        assert!(
            fs::read_to_string(tmp.path().join("working").join(LOCAL))
                .unwrap()
                .contains("disabled")
        );
    }

    #[test]
    fn non_git_project_directory_can_receive_a_pin_without_git_exclude() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("plain-project");
        fs::create_dir_all(&folder).unwrap();
        let global = tmp.path().join("global.jsonc");
        fs::write(&global, COMMON).unwrap();
        let models = two("plain", &folder, json!({"exceptAccounts":["x/a"]}));

        assert!(sync(&global, &models, &Value::Null).is_none());
        assert_eq!(value(&folder.join(LOCAL)), json!({"model":"p/b/g","providers":{"p":{"models":{"g":{"disabled":true}}}}}));
    }

    #[test]
    fn a_part_of_a_project_and_its_worktrees_follow_its_rule() {
        let mut models = two("app", Path::new("/w/app"), json!({"exceptAccounts":["x/b"],"parts":["tools","lib"]}));
        models.projects.insert("free".into(), Project::default());
        // `lib` is a project of its own and a part of `app`: both rules hold.
        models.projects.insert("lib".into(), Project { folder: Some("/w/lib".into()), except_accounts: vec!["x/c".into()], ..Project::default() });
        let folders = ["/w/app", "/w/tools", "/trees/fix", "/w/other"].map(str::to_owned);
        let paths = |folder: &str| if folder == "/trees/fix" { vec!["/w/app".into()] } else { vec![folder.into()] };
        let found = places(&models, &json!({"free":{"folder":"/w/free"}}), &folders, paths);
        let at = |topics: &[&str], folder: &str| (topics.iter().map(|topic| topic.to_string()).collect::<Vec<_>>(), Some(folder.to_owned()));
        assert_eq!(found, [at(&["app"], "/w/app"), at(&["free"], "/w/free"), at(&["lib", "app"], "/w/lib"),
            at(&["app"], "/w/tools"), at(&["app"], "/trees/fix"), at(&[], "/w/other")]);
        let config = json!({"providers":{"p":{"models":{"g":{},"b/g":{}}}}});
        assert_eq!(hidden(&models, &["lib".into(), "app".into()], &config), hidden(&models, &["app".into()], &config));
    }

    #[test]
    fn a_refused_default_model_moves_to_an_account_the_project_takes() {
        for (usual, refused, expected) in [("p/b/g", "x/b", json!("p/g")), ("p/g", "x/a", json!("p/b/g")), ("p/g", "x/b", json!(null)), ("q/g", "x/a", json!(null))] {
            let models = two("app", Path::new("/w"), json!({"exceptAccounts":[refused]}));
            let config = json!({"model":usual,"providers":{"p":{"models":{"g":{},"b/g":{}}}}});
            assert_eq!(hidden(&models, &["app".into()], &config).unwrap()["model"], expected, "{usual} {refused}");
        }
    }

    #[test]
    fn projects_without_an_account_or_marker_are_skipped_before_git() {
        assert!(!needs_sync(None, false));
        assert!(needs_sync(None, true));
        assert!(needs_sync(Some(&Value::Null), false));
    }

    #[test]
    fn one_provider_names_the_account_in_every_row_and_forgets_removed_accounts() {
        let tmp = tempfile::tempdir().unwrap();
        let global = tmp.path().join("global.jsonc");
        fs::write(&global, r#"{ // kept
"providers":{"p":{"models":{"g":{"name":"G","modelID":"main/a/g","limit":12},"plain":{},"foreign/x":{"modelID":"foreign/x"}}}}}"#).unwrap();
        let mut models = two("app", tmp.path(), json!({}));
        assert_eq!(sync(&global, &models, &Value::Null), None);
        let text = fs::read_to_string(&global).unwrap();
        assert!(text.contains("// kept"));
        let row = |name: &str, id: &str| json!({"name":name,"modelID":id});
        assert_eq!(value(&global)["providers"], json!({"p":{"models":{
            "g":{"name":"G · a","modelID":"one/a/g","limit":12},"b/g":{"name":"G · b","modelID":"two/a/g","limit":12},
            "plain":row("plain · a","one/plain"),"b/plain":row("plain · b","two/plain"),"foreign/x":{"modelID":"foreign/x"}}}}));
        assert_eq!(sync(&global, &models, &Value::Null), None);
        assert_eq!(fs::read_to_string(&global).unwrap(), text, "a second pass changes nothing");
        models.accounts.remove("b");
        sync(&global, &models, &Value::Null);
        let keys: Vec<_> = value(&global)["providers"]["p"]["models"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys.len(), 3, "{keys:?}");
        assert!(!tmp.path().join(LOCAL).exists());
    }

    #[test]
    fn git_exclude_write_failure_is_not_reported_as_jsonc_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("project");
        fs::create_dir_all(&repo).unwrap();
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let common = repo.join(".git");
        fs::remove_file(common.join("info/exclude")).unwrap();
        fs::create_dir_all(common.join("info/exclude")).unwrap();
        let global = tmp.path().join("global.jsonc");
        fs::write(&global, COMMON).unwrap();
        let models = two("project", &repo, json!({"exceptAccounts":["x/b"]}));

        let problem = sync(&global, &models, &Value::Null).unwrap();
        assert!(problem.contains("настройки OpenCode обновлены"));
        assert!(problem.contains("исключени") && problem.contains(" Git"));
        assert!(!problem.contains("формат JSONC"));
    }
    #[test]
    fn settings_of_a_project_come_and_go_without_touching_others() {
        let tree = json!({"model":"p/b/g","providers":{"p":{"models":{"g":{"disabled":true}}}}});
        let text = r#"{ // kept
"providers":{"p":{"models":{"g":{"extra":1}}}},}"#;
        let laid = edited(text, |root| overlay(root, &tree)).unwrap();
        assert!(laid.contains("// kept"));
        assert_eq!(parse(&laid).unwrap().to_serde_value().unwrap()["providers"]["p"]["models"]["g"], json!({"extra":1,"disabled":true}));
        let back = edited(&laid, |root| { withdraw(root, &tree); Ok(()) }).unwrap();
        assert_eq!(parse(&back).unwrap().to_serde_value(), parse(text).unwrap().to_serde_value());
        let changed = laid.replace("p/b/g", "own/model");
        assert!(edited(&changed, |root| { withdraw(root, &tree); Ok(()) }).unwrap().contains("own/model"));
    }

    #[test]
    fn syncs_configured_projects_and_clears_only_owned_pins() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let old = r#"{"theme":"own"}"#;
        for name in ["video_watching", "TelegramAuto"] {
            let file = home.join("PycharmProjects").join(name).join(LOCAL);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, old).unwrap();
        }
        let repo = home.join("PycharmProjects/TelegramAuto");
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=test",
                "-c",
                "user.email=test",
                "commit",
                "-qm",
                "initial",
                "--allow-empty",
            ],
            vec!["worktree", "add", "-q", "--detach", "../../linked"],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let mut models = two("missing", &home.join("missing"), json!({"exceptAccounts":["x/b"]}));
        for name in ["video_watching", "TelegramAuto"] {
            let project = models.projects.entry(name.to_lowercase()).or_default();
            project.folder = Some(home.join("PycharmProjects").join(name).display().to_string());
            project.except_accounts = vec!["x/b".into()];
        }
        let global = home.join("opencode.jsonc");
        fs::write(&global, COMMON).unwrap();
        // What herder up to 29.12.2026 left in a worktree: a provider of the account.
        let linked = home.join("linked").join(LOCAL);
        fs::create_dir_all(linked.parent().unwrap()).unwrap();
        fs::write(&linked, r#"{"providers":{"p":{"name":"GPT · a","models":{"g":{"modelID":"one/g"}}}}}"#).unwrap();
        fs::write(linked.with_extension("jsonc.herder-pins"),
            r#"{"created":true,"pins":{"p":{"name":"GPT · a","models":{"g":{"modelID":"one/g"}}}}}"#).unwrap();
        assert!(sync(&global, &models, &Value::Null).unwrap().contains("missing"));
        assert_eq!(value(&linked), json!({"providers":{"p":{"models":{"b/g":{"disabled":true}}}}}));
        let file = repo.join(LOCAL);
        assert_eq!(value(&file)["theme"], "own");
        assert_eq!(fs::read_to_string(file.with_extension("jsonc.herder.bak")).unwrap(), old);
        models.projects.get_mut("telegramauto").unwrap().except_accounts = vec!["x/a".into()];
        sync(&global, &models, &Value::Null);
        assert_eq!(value(&linked), json!({"model":"p/b/g","providers":{"p":{"models":{"g":{"disabled":true}}}}}));
        models.projects.get_mut("telegramauto").unwrap().except_accounts.clear();
        fs::write(&file, fs::read_to_string(&file).unwrap().replace("p/b/g", "own/g")).unwrap();
        sync(&global, &models, &Value::Null);
        assert!(!linked.exists());
        assert_eq!(value(&file), json!({"theme":"own","model":"own/g"}));
        fs::write(&linked, "untouched").unwrap();
        sync(&global, &models, &Value::Null);
        assert_eq!(fs::read_to_string(linked).unwrap(), "untouched");
    }

    #[test]
    fn tracked_project_config_is_reported_and_left_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("project");
        let config = repo.join(LOCAL);
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(
            &config,
            r#"{"providers":{"opencodex":{"models":{"g":{"modelID":"main/g"}}}}}"#,
        )
        .unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=test",
                "-c",
                "user.email=test",
                "add",
                LOCAL,
            ],
            vec![
                "-c",
                "user.name=test",
                "-c",
                "user.email=test",
                "commit",
                "-qm",
                "tracked config",
            ],
        ] {
            assert!(Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let original = fs::read_to_string(&config).unwrap();
        let global = tmp.path().join("global.jsonc");
        fs::write(&global, COMMON).unwrap();
        let models = two("project", &repo, json!({"exceptAccounts":["x/b"]}));

        let problem = sync(&global, &models, &Value::Null).unwrap();
        assert!(problem.contains("отслеживается Git"));
        assert_eq!(fs::read_to_string(config).unwrap(), original);
    }
}
