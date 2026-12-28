//! OpenCode V2 merges providers by key. A project override for the original
//! provider therefore cannot change the provider stored in a worker session.
use crate::application::{
    coordination::{
        channel_store::ChannelStore,
        hand_out::known_projects,
        worker_models::{WorkerModels, file},
    },
    router_quota::path,
};
use jsonc_parser::cst::{CstInputValue as Input, CstObject, CstRootNode};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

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
fn pinned(base: &Value, alias: &str, prefix: &str, known: &[&str]) -> io::Result<Value> {
    let mut result = base.clone();
    let models = result
        .get_mut("models")
        .and_then(Value::as_object_mut)
        .ok_or_else(invalid)?;
    if models.values().any(|model| !model.is_object()) {
        return Err(invalid());
    }
    models.retain(|name, model| {
        let id = model["modelID"].as_str().unwrap_or(name);
        let suffix = match id.split_once('/') {
            None => id,
            Some((owner, suffix)) if known.contains(&owner) => suffix,
            Some(_) => return false,
        };
        model["modelID"] = json!(format!("{prefix}/{suffix}"));
        true
    });
    let name = base["name"].as_str().unwrap_or("GPT");
    let name = name
        .strip_suffix(')')
        .and_then(|trimmed| trimmed.rsplit_once(" (").map(|(base, _)| base))
        .unwrap_or(name);
    result["name"] = json!(format!(
        "{name} · {alias}"
    ));
    Ok(result)
}
fn override_text(text: &str, provider: &str, pin: &Value) -> io::Result<String> {
    let root = parse(text)?;
    let target = root
        .object_value()
        .and_then(|o| o.object_value_or_create("providers"))
        .and_then(|o| o.object_value_or_create(provider))
        .ok_or_else(invalid)?;
    put(&target, "name", &pin["name"]);
    let models = target
        .object_value_or_create("models")
        .ok_or_else(invalid)?;
    for (name, row) in pin["models"].as_object().ok_or_else(invalid)? {
        put(
            &models.object_value_or_create(name).ok_or_else(invalid)?,
            "modelID",
            &row["modelID"],
        );
    }
    Ok(root.to_string())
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
fn worktrees(folder: &Path) -> io::Result<Vec<PathBuf>> {
    if !folder.is_dir() {
        return Err(invalid());
    }
    let mut paths = vec![folder.to_owned()];
    if folder.join(".git").exists() {
        let out = Command::new("git")
            .current_dir(folder)
            .args(["worktree", "list", "--porcelain", "-z"])
            .output()?;
        if !out.status.success() {
            return Err(invalid());
        }
        paths.extend(
            std::str::from_utf8(&out.stdout)
                .map_err(|_| invalid())?
                .split('\0')
                .filter_map(|s| s.strip_prefix("worktree "))
                .map(PathBuf::from)
                .filter(|p| p.as_path() != folder && p.is_dir()),
        );
    }
    Ok(paths)
}
fn clear(text: &str, pins: &Value) -> io::Result<String> {
    let root = parse(text)?;
    let Some(providers) = root
        .object_value()
        .and_then(|o| o.object_value("providers"))
    else {
        return Ok(text.into());
    };
    let remove = |obj: &CstObject, key: &str, expected: &Value| {
        if let Some(prop) = obj.get(key)
            && prop.value().and_then(|v| v.to_serde_value()).as_ref() == Some(expected)
        {
            prop.remove();
        }
    };
    for (id, pin) in pins.as_object().ok_or_else(invalid)? {
        let Some(target) = providers.object_value(id) else {
            continue;
        };
        remove(&target, "name", &pin["name"]);
        if let Some(models) = target.object_value("models") {
            for (name, row) in pin["models"].as_object().ok_or_else(invalid)? {
                if let Some(model) = models.object_value(name) {
                    remove(&model, "modelID", &row["modelID"]);
                }
            }
        }
    }
    Ok(root.to_string())
}
fn apply(mut text: String, pins: &Value) -> io::Result<String> {
    for (provider, pin) in pins.as_object().ok_or_else(invalid)? {
        text = override_text(&text, provider, pin)?;
    }
    Ok(text)
}
// Keep only the public fields written here, never provider credentials.
fn local(file: &Path, pins: Option<&Value>) -> io::Result<()> {
    let marker = file.with_extension("jsonc.herder-pins");
    let previous = if marker.try_exists()? {
        Some(fs::read_to_string(&marker)?)
    } else {
        None
    };
    if previous.is_none() && pins.is_none() {
        return Ok(());
    }
    let state: Value = match previous.as_deref() {
        Some(raw) => serde_json::from_str(raw).map_err(|_| invalid())?,
        None => Value::Null,
    };
    let old = if file.try_exists()? {
        Some(fs::read_to_string(file)?)
    } else {
        None
    };
    let created = old.is_none() || state["created"] == true;
    if let Some(pins) = pins {
        let before = old.as_deref().unwrap_or("{}");
        let new = apply(before.to_owned(), pins)?;
        replace(file, old.as_deref(), &new)?;
        replace(
            &marker,
            previous.as_deref(),
            &json!({"created":created,"pins":pins}).to_string(),
        )?;
    } else {
        if let Some(text) = old.as_deref() {
            if created && !file.is_symlink() && text == apply("{}".into(), &state["pins"])? {
                fs::remove_file(file)?;
            } else {
                replace(file, Some(text), &clear(text, &state["pins"])?)?;
            }
        }
        fs::remove_file(marker)?;
    }
    Ok(())
}
fn providers(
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
            let valid = [alias, provider, prefix].iter().all(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            });
            let known = models
                .accounts
                .values()
                .filter_map(|accounts| accounts.get(provider).map(String::as_str))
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
fn sync(global: &Path, models: &WorkerModels, known: &Value) -> Option<String> {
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
        let trees = worktrees(folder).unwrap_or_else(|_| {
            problems.push(format!(
                "{topic}: не удалось получить список рабочих деревьев Git"
            ));
            vec![folder.to_owned()]
        });
        for tree in trees {
            if let Err(err) = local(&tree.join(LOCAL), pin) {
                let reason = match err.kind() {
                    io::ErrorKind::PermissionDenied => "нет доступа",
                    io::ErrorKind::Other | io::ErrorKind::InvalidData => "проверьте формат JSONC",
                    _ => "ошибка чтения или записи",
                };
                problems.push(format!(
                    "{topic} ({}): настройки OpenCode не обновлены, {reason}",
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
    sync(
        &global,
        models,
        &known_projects(store, models).unwrap_or_default(),
    )
}
pub fn initialize(store: &ChannelStore) -> io::Result<()> {
    let (models, error) = file::read(store);
    if let Some(problem) = error.or_else(|| update(store, &models)) {
        return Err(io::Error::other(problem));
    }
    Ok(())
}
pub fn save(
    store: &ChannelStore,
    models: WorkerModels,
) -> io::Result<(WorkerModels, Option<String>)> {
    let (previous, _) = file::read(store);
    let models = file::write(store, models)?;
    // tidy drops a project when its account was the last custom setting.
    let mut pending = models.clone();
    for (topic, mut project) in previous.projects {
        if project.account.take().is_some() {
            pending.projects.entry(topic).or_insert(project);
        }
    }
    let problem = update(store, &pending);
    Ok((models, problem))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_accounts_skip_missing_config_and_broken_files_are_isolated() {
        let tmp = tempfile::tempdir().unwrap();
        let global = tmp.path().join("global.jsonc");
        let mut models = WorkerModels::default();
        assert!(sync(&global, &models, &Value::Null).is_none());
        models.accounts = serde_json::from_value(json!({"a":{"p":"prefix"}})).unwrap();
        for name in ["broken", "working"] {
            let folder = tmp.path().join(name);
            fs::create_dir_all(folder.join(".opencode")).unwrap();
            let project = models.projects.entry(name.into()).or_default();
            project.account = Some("a".into());
            project.folder = Some(folder.display().to_string());
        }
        assert!(
            sync(&global, &models, &Value::Null)
                .unwrap()
                .contains("working")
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
                .contains("prefix/g")
        );
    }
    #[test]
    fn aliases_keep_model_options_and_local_comments() {
        let base = json!({"name":"GPT","settings":{"key":"private"},"models":{"short":{"modelID":"main/real","limit":12},"default":{},"foreign":{"modelID":"omniroute/x/y"},"own":{"modelID":"p4a08eb/z"},"nested":{"modelID":"main/a/b"}}});
        for prefix in ["one", "two"] {
            let pin = pinned(&base, "alias", prefix, &["main", "p4a08eb"]).unwrap();
            assert_eq!(pin["models"]["short"]["limit"], 12);
            assert!(pin["models"].get("foreign").is_none());
            assert_eq!(pin["models"]["own"]["modelID"], format!("{prefix}/z"));
            assert_eq!(pin["models"]["nested"]["modelID"], format!("{prefix}/a/b"));
            let text = override_text(
                "{ // kept\n\"providers\":{\"p\":{\"models\":{\"short\":{\"extra\":true}}}},}",
                "p",
                &pin,
            )
            .unwrap();
            assert!(text.contains("// kept") && !text.contains("private"));
            let value = parse(&text).unwrap().to_serde_value().unwrap();
            let rows = &value["providers"]["p"]["models"];
            assert_eq!(rows["short"]["extra"], true);
            assert_eq!(rows["short"]["modelID"], format!("{prefix}/real"));
            assert_eq!(rows["default"]["modelID"], format!("{prefix}/default"));
            assert!(rows.get("foreign").is_none());
            assert_eq!(rows["nested"]["modelID"], format!("{prefix}/a/b"));
            assert_eq!(override_text(&text, "p", &pin).unwrap(), text);
        }
    }

    #[test]
    fn pin_name_drops_trailing_bracketed_account_name() {
        let base = json!({"name":"OpenCodex (Maha)","models":{"m":{}}});
        let pin = pinned(&base, "pro100", "p4a08eb", &["main", "p4a08eb"]).unwrap();
        assert_eq!(pin["name"], "OpenCodex · pro100");
    }
    #[test]
    fn syncs_configured_projects_and_clears_only_owned_pins() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let old = r#"{"providers":{"opencodex":{"models":{"g":{"modelID":"p4a08eb/g"}}}}}"#;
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
        let mut models = WorkerModels::default();
        models.accounts = serde_json::from_value(
            json!({"maha":{"opencodex":"main"},"pro100":{"opencodex":"p4a08eb"}}),
        )
        .unwrap();
        for name in ["missing", "video_watching", "TelegramAuto"] {
            let project = models.projects.entry(name.to_lowercase()).or_default();
            project.folder = Some(
                home.join("PycharmProjects")
                    .join(name)
                    .display()
                    .to_string(),
            );
            project.account = Some("pro100".into());
        }
        let global = home.join("opencode.jsonc");
        fs::write(&global, old).unwrap();
        assert!(
            sync(&global, &models, &Value::Null)
                .unwrap()
                .contains("missing")
        );
        let linked = home.join("linked").join(LOCAL);
        assert!(fs::read_to_string(&linked).unwrap().contains("p4a08eb/g"));
        let config = parse(&fs::read_to_string(&global).unwrap())
            .unwrap()
            .to_serde_value()
            .unwrap();
        assert_eq!(
            config["providers"]["opencodex-herder-maha"]["models"]["g"]["modelID"],
            "main/g"
        );
        models.projects.get_mut("telegramauto").unwrap().account = Some("maha".into());
        assert!(
            sync(&global, &models, &Value::Null)
                .unwrap()
                .contains("missing")
        );
        assert!(fs::read_to_string(&linked).unwrap().contains("main/g"));
        assert_eq!(
            fs::read_to_string(repo.join(LOCAL).with_extension("jsonc.herder.bak")).unwrap(),
            old
        );
        models.projects.get_mut("telegramauto").unwrap().account = None;
        let file = repo.join(LOCAL);
        fs::write(
            &file,
            fs::read_to_string(&file)
                .unwrap()
                .replace("main/g", "custom/g"),
        )
        .unwrap();
        sync(&global, &models, &Value::Null);
        assert!(!linked.exists());
        let kept = fs::read_to_string(file).unwrap();
        assert!(kept.contains("custom/g") && !kept.contains("maha"));
        fs::write(&linked, "untouched").unwrap();
        sync(&global, &models, &Value::Null);
        assert_eq!(fs::read_to_string(linked).unwrap(), "untouched");
    }
}
