//! OpenCode V2 merges providers by key. A project override for the original
//! provider therefore cannot change the provider stored in a worker session.
use crate::application::{
    coordination::{
        channel::topic_for_workspace,
        channel_store::ChannelStore,
        hand_out::known_projects,
        worker_models::{WorkerModels, file, tidy},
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
    io::Error::other("invalid worker account or OpenCode configuration")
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
fn pinned(base: &Value, alias: &str, prefix: &str) -> io::Result<Value> {
    let mut result = base.clone();
    let models = result
        .get_mut("models")
        .and_then(Value::as_object_mut)
        .ok_or_else(invalid)?;
    for (name, model) in models {
        if !model.is_object() {
            return Err(invalid());
        }
        let id = model["modelID"]
            .as_str()
            .unwrap_or(name)
            .rsplit('/')
            .next()
            .ok_or_else(invalid)?;
        model["modelID"] = json!(format!("{prefix}/{id}"));
    }
    result["name"] = json!(format!(
        "{} · {alias}",
        base["name"].as_str().unwrap_or("GPT")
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
fn import(models: &mut WorkerModels, home: &Path) -> io::Result<()> {
    models.accounts = serde_json::from_value(
        json!({"maha":{"opencodex":"main"},"pro100":{"opencodex":"p4a08eb"}}),
    )
    .map_err(io::Error::other)?;
    for name in ["video_watching", "TelegramAuto"] {
        let folder = home.join("PycharmProjects").join(name);
        let local = folder.join(LOCAL);
        if !local.try_exists()? {
            continue;
        }
        let config = parse(&fs::read_to_string(local)?)?
            .to_serde_value()
            .ok_or_else(invalid)?;
        let Some(rows) = config["providers"]["opencodex"]["models"].as_object() else {
            continue;
        };
        let ids: Vec<_> = rows
            .values()
            .filter_map(|v| v["modelID"].as_str())
            .collect();
        if let Some((alias, _)) = models.accounts.iter().find(|(_, map)| {
            !ids.is_empty()
                && ids.iter().all(|id| {
                    id.split_once('/')
                        .is_some_and(|(prefix, _)| prefix == map["opencodex"])
                })
        }) {
            let project = models
                .projects
                .entry(topic_for_workspace(name).ok_or_else(invalid)?)
                .or_default();
            project.account.get_or_insert_with(|| alias.clone());
            project
                .folder
                .get_or_insert_with(|| folder.display().to_string());
        }
    }
    Ok(())
}
fn sync(global: &Path, models: &WorkerModels, known: &Value) -> io::Result<()> {
    let text = fs::read_to_string(global)?;
    let root = parse(&text)?;
    let config = root.to_serde_value().ok_or_else(invalid)?;
    let providers = root
        .object_value()
        .and_then(|o| o.object_value("providers"))
        .ok_or_else(invalid)?;
    let mut edits = std::collections::BTreeMap::new();
    for (alias, map) in &models.accounts {
        for (provider, prefix) in map {
            if [alias, provider, prefix].iter().any(|s| {
                s.is_empty()
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            }) {
                return Err(invalid());
            }
            let pin = pinned(&config["providers"][provider], alias, prefix)?;
            put(&providers, &format!("{provider}-herder-{alias}"), &pin);
            for (topic, project) in &models.projects {
                if project.account.as_ref() != Some(alias) {
                    continue;
                }
                let folder = project
                    .folder
                    .as_deref()
                    .or_else(|| known[topic]["folder"].as_str())
                    .ok_or_else(invalid)?;
                for tree in worktrees(Path::new(folder))? {
                    let file = tree.join(LOCAL);
                    let old = if file.try_exists()? {
                        Some(fs::read_to_string(&file)?)
                    } else {
                        None
                    };
                    let (original, content) =
                        edits.entry(file).or_insert_with(|| (old, String::new()));
                    let before = if content.is_empty() {
                        original.as_deref().unwrap_or("{}")
                    } else {
                        content.as_str()
                    };
                    *content = override_text(before, provider, &pin)?;
                }
            }
        }
    }
    replace(global, Some(&text), &root.to_string())?;
    for (file, (old, new)) in edits {
        replace(&file, old.as_deref(), &new)?;
    }
    Ok(())
}
fn global() -> Option<PathBuf> {
    path("OPENCODE_CONFIG_DIR", ".config/opencode", "opencode.jsonc")
}
pub fn initialize(store: &ChannelStore) -> io::Result<()> {
    let Some(config) = global().filter(|p| p.is_file()) else {
        return Ok(());
    };
    let (mut models, error) = file::read(store);
    if error.is_some() {
        return Err(invalid());
    }
    if models.accounts.is_empty() {
        import(
            &mut models,
            &PathBuf::from(std::env::var_os("HOME").ok_or_else(invalid)?),
        )?;
        save(store, models)?;
    } else {
        sync(&config, &models, &known_projects(store, &models)?)?;
    }
    Ok(())
}
pub fn save(store: &ChannelStore, models: WorkerModels) -> io::Result<WorkerModels> {
    let models = tidy(models);
    if models
        .projects
        .values()
        .filter_map(|p| p.account.as_ref())
        .any(|a| models.accounts.get(a).is_none_or(|m| m.is_empty()))
    {
        return Err(invalid());
    }
    if !models.accounts.is_empty() {
        sync(
            &global().ok_or_else(invalid)?,
            &models,
            &known_projects(store, &models)?,
        )?;
    }
    file::write(store, models)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aliases_keep_model_options_and_local_comments() {
        let base = json!({"name":"GPT","settings":{"key":"private"},"models":{"short":{"modelID":"main/real","limit":12},"default":{}}});
        for prefix in ["one", "two"] {
            let pin = pinned(&base, "alias", prefix).unwrap();
            assert_eq!(pin["models"]["short"]["limit"], 12);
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
            assert_eq!(override_text(&text, "p", &pin).unwrap(), text);
        }
    }
    #[test]
    fn imports_both_projects_and_updates_linked_trees_once() {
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
        import(&mut models, home).unwrap();
        assert_eq!(models.projects.len(), 2);
        assert!(
            models
                .projects
                .values()
                .all(|p| p.account.as_deref() == Some("pro100"))
        );
        let global = home.join("opencode.jsonc");
        fs::write(&global, old).unwrap();
        sync(&global, &models, &Value::Null).unwrap();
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
        sync(&global, &models, &Value::Null).unwrap();
        assert!(fs::read_to_string(&linked).unwrap().contains("main/g"));
        assert_eq!(
            fs::read_to_string(repo.join(LOCAL).with_extension("jsonc.herder.bak")).unwrap(),
            old
        );
        models.projects.get_mut("telegramauto").unwrap().account = None;
        fs::write(&linked, "untouched").unwrap();
        sync(&global, &models, &Value::Null).unwrap();
        assert_eq!(fs::read_to_string(linked).unwrap(), "untouched");
    }
}
