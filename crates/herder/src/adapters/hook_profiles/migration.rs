//! One profile/file at a time. Never change a harness's trust configuration.
pub(super) mod proof;

use super::{
    Profile,
    legacy::{Old, classify, words},
};
use crate::application::harness_hook::{EVENTS, Part, settings};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
struct Receipt {
    before: String,
    after: String,
}

pub async fn run(profile: Profile, undo: bool) -> Result<String, Box<dyn std::error::Error>> {
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};
    let home = std::env::home_dir().ok_or("no home directory")?;
    let root = profile.directory(&home).canonicalize()?;
    let files = profile.files(&root);
    // Per-file receipt, profile selection comes from the same environment as
    // the harness. settings.local.json is processed on a second invocation.
    let (file, backup) = select(&files, undo, &home, &root)?;
    if !file.exists() && !backup.exists() {
        return Ok("Нет старых записей хуков.".into());
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(file.with_extension("agent-herder-move.lock"))?;
    lock.lock()?;
    let meta = fs::symlink_metadata(&file)?;
    if !meta.is_file() {
        return Err("expected a regular profile file, not a symlink".into());
    }
    let current = fs::read_to_string(&file)?;
    let saved: Option<Receipt> = match fs::read(&backup) {
        Ok(data) => Some(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if undo {
        let saved = saved.ok_or("no migration backup for this profile")?;
        if undo_bytes(&saved, &current)? {
            replace(&file, &current, &saved.before)?;
        }
        return Ok(format!("Восстановлено побайтно: {}", file.display()));
    }
    if saved.as_ref().is_some_and(|saved| saved.after == current) {
        return Ok(format!("Перенос уже выполнен: {}", file.display()));
    }
    let mut doc = serde_json::from_str::<Value>(&current)?;
    if doc["disableAllHooks"] == true || doc["allowManagedHooksOnly"] == true {
        return Err("profile disables plugin hooks; no changes made".into());
    }
    let dir = settings::directory(&home);
    let parts = load_parts(&dir)?;
    let count = remove(&mut doc, &home, &root, &parts, profile)?;
    if count == 0 {
        return Ok("Нет старых записей хуков.".into());
    }
    let after = serde_json::to_string_pretty(&doc)? + "\n";
    let receipt = Receipt {
        before: current,
        after,
    };
    if saved.is_some_and(|saved| saved.before != receipt.before || saved.after != receipt.after) {
        return Err("profile differs from the saved migration; keep the receipt and reconcile the edits before moving".into());
    }
    proof::ready(profile).await?;
    settings::atomic(&backup, &serde_json::to_vec(&receipt)?)?;
    replace(&file, &receipt.before, &receipt.after)?;
    Ok(format!(
        "Перенесено записей: {count}. Копия для отката: {}",
        backup.display()
    ))
}

fn select(
    files: &[PathBuf],
    undo: bool,
    home: &Path,
    root: &Path,
) -> io::Result<(PathBuf, PathBuf)> {
    let receipt = |p: &Path| p.with_extension("agent-herder-move.json");
    let file = if undo {
        files
            .iter()
            .rev()
            .find(|p| {
                let Ok(data) = fs::read(receipt(p)) else {
                    return false;
                };
                let Ok(saved) = serde_json::from_slice::<Receipt>(&data) else {
                    return true;
                };
                fs::read_to_string(p).map_or(true, |current| current != saved.before)
            })
            .or_else(|| files.iter().rev().find(|p| receipt(p).exists()))
    } else {
        let mut found = None;
        for file in files {
            let text = match fs::read_to_string(file) {
                Ok(text) => text,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let doc: Value = serde_json::from_str(&text)?;
            let ours = EVENTS.iter().any(|event| {
                super::legacy::entries(&doc, event)
                    .any(|(_, hook)| hook["enabled"] != false && old(hook, home, root).is_some())
            });
            if ours {
                found = Some(file);
                break;
            }
        }
        found.or_else(|| files.iter().find(|p| receipt(p).exists()))
    }
    .or_else(|| files.first())
    .ok_or(io::ErrorKind::NotFound)?;
    Ok((file.to_owned(), receipt(file)))
}

fn load_parts(dir: &Path) -> io::Result<Vec<Part>> {
    let (mut parts, warnings) = settings::catalogue(settings::settings(dir)?.external);
    if !warnings.is_empty() {
        return Err(io::Error::other(warnings.join("; ")));
    }
    settings::configured(dir, &mut parts);
    Ok(parts)
}

fn old(hook: &Value, home: &Path, root: &Path) -> Option<(Old, Vec<String>)> {
    if hook["type"] != "command" {
        return None;
    }
    let argv = words(hook["command"].as_str()?)?;
    Some((classify(&argv, home, root)?, argv))
}

fn remove(
    doc: &mut Value,
    home: &Path,
    root: &Path,
    parts: &[Part],
    profile: Profile,
) -> Result<usize, String> {
    let mut count = 0;
    let Some(events) = doc.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(0);
    };
    for (event, groups) in events
        .iter_mut()
        .filter(|(event, _)| EVENTS.contains(&event.as_str()))
    {
        let Some(groups) = groups.as_array_mut() else {
            continue;
        };
        let mut emptied = Vec::new();
        for (index, group) in groups.iter_mut().enumerate() {
            let matcher = group["matcher"]
                .as_str()
                .filter(|m| !m.is_empty() && *m != "*")
                .map(str::to_owned);
            let Some(hooks) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                continue;
            };
            for hook in hooks.iter() {
                let Some((kind, argv)) = old(hook, home, root) else {
                    continue;
                };
                if hook["enabled"] == false {
                    continue;
                }
                let replacement = parts.iter().any(|part| {
                    part.enabled
                        && part.events.contains(event)
                        && part.profile.as_deref().is_none_or(|id| id == profile.id())
                        && match kind {
                            Old::Account => part.id == "account-rule",
                            Old::Loop => part.id == "loop-guard",
                            Old::Graphify => part.command == argv && part.matcher == matcher,
                            Old::SharedSession => false,
                        }
                });
                if kind != Old::SharedSession && !replacement {
                    return Err(format!(
                        "Нет включённой замены для {kind:?} ({event}); файл не изменён."
                    ));
                }
            }
            let before = hooks.len();
            hooks.retain(|hook| hook["enabled"] == false || old(hook, home, root).is_none());
            count += before - hooks.len();
            // Remove only a group made empty by this edit, not foreign settings.
            if before > 0 && hooks.is_empty() {
                emptied.push(index);
            }
        }
        for index in emptied.into_iter().rev() {
            groups.remove(index);
        }
    }
    Ok(count)
}

fn undo_bytes(saved: &Receipt, current: &str) -> Result<bool, &'static str> {
    if saved.before == current {
        return Ok(false);
    }
    if saved.after == current {
        return Ok(true);
    }
    Err("profile changed after migration; undo would overwrite those edits")
}

fn replace(path: &Path, expected: &str, next: &str) -> io::Result<()> {
    if fs::read_to_string(path)? != expected {
        return Err(io::Error::other(
            "profile changed during migration; no write made",
        ));
    }
    settings::atomic(path, next.as_bytes())?;
    if fs::read(path)? != next.as_bytes() {
        return Err(io::Error::other(
            "profile was edited after the atomic replacement; inspect the backup",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_filter_keeps_foreign_entries_and_requires_graphify_replacement() {
        let home = Path::new("/tmp/fixture");
        let root = home.join(".codex");
        let original = json!({"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[
            {"type":"command","command":"/tmp/fixture/.local/bin/graphify hook-check"},
            {"type":"command","command":"/outside/graphify hook-check"},
            {"type":"command","command":"bash /tmp/fixture/.codex/hooks/shared_session_register.sh heart"}
        ]}]},"foreign":true});
        let mut doc = original.clone();
        let (parts, _) = settings::catalogue(vec![]);
        assert!(remove(&mut doc, home, &root, &parts, Profile::Codex).is_err());
        let graphify = serde_json::from_value(json!({
            "id":"graphify","title":"Граф","description":"Граф проекта.",
            "events":["PreToolUse"],"matcher":"Bash","timeoutMs":300,
            "command":["/tmp/fixture/.local/bin/graphify","hook-check"]
        }))
        .unwrap();
        let (parts, warnings) = settings::catalogue(vec![graphify]);
        assert!(warnings.is_empty());
        assert_eq!(remove(&mut doc, home, &root, &parts, Profile::Codex), Ok(2));
        assert_eq!(
            doc["hooks"]["PreToolUse"][0]["hooks"],
            json!([{"type":"command","command":"/outside/graphify hook-check"}])
        );
        assert_eq!(doc["foreign"], true);
        assert!(
            old(
                &json!({"type":"command","command":"python3 /foreign/loop_guard.py"}),
                home,
                &root
            )
            .is_none()
        );
    }

    #[test]
    fn undo_restores_original_bytes_and_never_overwrites_later_edits() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hooks.json");
        let before = "{\r\n  \"hooks\" : {} }\r\n";
        let saved = Receipt {
            before: before.into(),
            after: "{}\n".into(),
        };
        fs::write(&file, before).unwrap();
        replace(&file, before, &saved.after).unwrap();
        let current = fs::read_to_string(&file).unwrap();
        assert_eq!(undo_bytes(&saved, &current), Ok(true));
        replace(&file, &current, &saved.before).unwrap();
        assert_eq!(fs::read(&file).unwrap(), before.as_bytes());
        assert_eq!(undo_bytes(&saved, before), Ok(false));
        assert!(undo_bytes(&saved, "independent edit").is_err());
        assert!(replace(&file, "wrong version", "{}").is_err());
        assert_eq!(
            select(&[file.clone()], false, dir.path(), dir.path())
                .unwrap()
                .0,
            file
        );
    }
}
