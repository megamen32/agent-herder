//! OpenCode keeps the shared source visible to a project allow despite the user deny.
use super::{connection::OpenCodeConnection, extension_edit, extensions};
use crate::{
    adapters::{
        ahap_contract::{Extension, ExtensionReceipt},
        skill_scope::{Policy, Rule, Store},
    },
    domain::{
        extension_change::{ExtensionAction, ExtensionChange},
        extensions::{ExtensionKind, ExtensionScope},
    },
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, &'static str>;

struct Settings {
    home: PathBuf,
    folder: PathBuf,
}

fn directory(config: &Value, path: &Path) -> bool {
    config.as_array().into_iter().flatten().any(|entry| {
        entry["type"] == "directory" && entry["path"].as_str().map(Path::new) == Some(path)
    })
}

impl Settings {
    fn from_config(config: &Value) -> Option<Self> {
        if let Some(home) = extensions::place(&Value::Null, config, None).home {
            let home = PathBuf::from(home);
            return Some(Self {
                folder: home.join(".config/opencode"),
                home,
            });
        }
        // A custom XDG directory is accepted only when reported by this local harness.
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let folder = std::env::var_os("OPENCODE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("XDG_CONFIG_HOME").map(|p| PathBuf::from(p).join("opencode"))
            })
            .unwrap_or_else(|| home.join(".config/opencode"));
        directory(config, &folder).then_some(Self { home, folder })
    }

    fn global(&self) -> PathBuf {
        config_file(&self.folder, false)
    }

    fn store(&self, global: &Path) -> Store {
        Store::for_scope(&self.home, &self.folder, global)
    }

    fn switch(&self, change: &ExtensionChange) -> Result<Option<ExtensionReceipt>> {
        let project = change
            .project
            .as_deref()
            .map(|p| {
                fs::canonicalize(p)
                    .ok()
                    .filter(|p| p.is_dir())
                    .ok_or("project_not_found")
            })
            .transpose()?;
        let off = change.change == ExtensionAction::Disable;
        let global = self.global();
        self.store(&global)
            .switch(
                &change.name,
                project.as_deref(),
                off,
                || {
                    let mut rules = BTreeMap::from([(global.clone(), Rule::DenyName)]);
                    if let Some(project) = &project {
                        let config = config_file(project, true);
                        if rules.contains_key(&config)
                            || (config.is_file()
                                && fs::canonicalize(&config).ok()
                                    == fs::canonicalize(&global).ok())
                        {
                            return Err("project_config_overlaps_global_config");
                        }
                        rules.insert(config, Rule::Allow);
                    }
                    Ok(Policy {
                        project: project.clone(),
                        rules,
                        copy: None,
                    })
                },
                extension_edit::SKILL_EDITOR,
            )
            .map(Some)
    }

    /// Global compatibility directories may not yet appear in the server's skill catalog.
    fn read_shared(&self, rows: &mut Vec<Extension>, config: &Value) {
        let roots = [
            self.home.join(".agents/skills"),
            self.home.join(".claude/skills"),
            self.folder.join("skills"),
        ];
        for root in roots {
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let source = entry.path().join("SKILL.md");
                let small =
                    fs::metadata(&source).is_ok_and(|m| m.is_file() && m.len() < 256 * 1024);
                let Some(text) = small.then(|| fs::read_to_string(&source).ok()).flatten() else {
                    continue;
                };
                let Some((name, description)) = skill_header(&text) else {
                    continue;
                };
                if rows
                    .iter()
                    .any(|r| r.kind == ExtensionKind::Skill && r.name == name)
                {
                    continue;
                }
                let status = if extensions::skill_disabled_from_config(config, &name) {
                    "disabled"
                } else {
                    "loaded"
                };
                rows.push(Extension {
                    kind: ExtensionKind::Skill,
                    name,
                    scope: ExtensionScope::Global,
                    status: status.into(),
                    project: None,
                    error: None,
                    transport: None,
                    target: None,
                    source: Some(source.to_string_lossy().into_owned()),
                    description: Some(description.chars().take(300).collect()),
                });
            }
        }
    }
}

fn skill_header(text: &str) -> Option<(String, String)> {
    let (_, rest) = text.strip_prefix("---")?.split_once('\n')?;
    let (header, _) = rest.split_once("\n---")?;
    let header: Value = serde_yaml_ng::from_str(header).ok()?;
    let name = header["name"].as_str()?.to_owned();
    let description = header["description"].as_str()?.to_owned();
    Some((name, description))
}

fn config_file(folder: &Path, project: bool) -> PathBuf {
    let names = [
        ".opencode/opencode.jsonc",
        ".opencode/opencode.json",
        "opencode.jsonc",
        "opencode.json",
    ];
    names
        .into_iter()
        .filter(|name| project || !name.starts_with('.'))
        .map(|name| folder.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| folder.join("opencode.jsonc"))
}

pub(super) async fn switch(
    peer: &OpenCodeConnection,
    change: &ExtensionChange,
) -> Result<Option<ExtensionReceipt>> {
    let config = extensions::get(peer, "/api/config", None)
        .await
        .map_err(|_| "source_unavailable")?;
    let settings = Settings::from_config(&config).ok_or("config_folder_unknown")?;
    let change = change.clone();
    tokio::task::spawn_blocking(move || settings.switch(&change))
        .await
        .map_err(|_| "skill_scope_files_not_writable")?
}

pub(super) async fn annotate(config: &Value, mut rows: Vec<Extension>) -> Vec<Extension> {
    let Some(settings) = Settings::from_config(config) else {
        return rows;
    };
    let config = config.clone();
    tokio::task::spawn_blocking(move || {
        settings.read_shared(&mut rows, &config);
        // The native inventory still works if the local journal cannot be read.
        let _ = settings.store(&settings.global()).annotate(&mut rows);
        rows
    })
    .await
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_wins_over_earlier_rules() {
        let legacy = r#"{"permission":{"skill":{"note":"deny","*":"deny"}}}"#;
        let after = (extension_edit::SKILL_EDITOR.render)(
            legacy,
            "note",
            &Rule::Allow,
            crate::adapters::skill_scope::Patch::Apply,
        )
        .unwrap();
        assert!(!extension_edit::skill_denied(&after, "note").unwrap());
        assert!(extension_edit::skill_denied(&after, "other").unwrap());
        let latest = r#"{"permissions":[{"action":"skill","resource":"*","effect":"deny"}]}"#;
        let after = (extension_edit::SKILL_EDITOR.render)(
            latest,
            "note",
            &Rule::Allow,
            crate::adapters::skill_scope::Patch::Apply,
        )
        .unwrap();
        assert!(!extension_edit::skill_denied(&after, "note").unwrap());
        assert!(extension_edit::skill_denied(&after, "other").unwrap());
    }

    #[test]
    fn project_permission_is_settings_only_and_reversible() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        let folder = tmp.path().join("global");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&folder).unwrap();
        let settings = Settings {
            home: tmp.path().to_owned(),
            folder,
        };
        let before = "{// project details\n}\n";
        let path = project.join("opencode.jsonc");
        fs::write(&path, before).unwrap();
        let mut change = ExtensionChange {
            change: ExtensionAction::ProjectOnly,
            kind: ExtensionKind::Skill,
            name: "note".to_owned(),
            project: Some(project.to_string_lossy().into_owned()),
            server: None,
            content: None,
            force: false,
        };
        assert!(settings.switch(&change).unwrap().unwrap().changed);
        assert!(extension_edit::skill_denied(
            &fs::read_to_string(settings.global()).unwrap(),
            "note"
        )
        .unwrap());
        assert!(
            !extension_edit::skill_denied(&fs::read_to_string(&path).unwrap(), "note").unwrap()
        );
        assert!(!project.join(".agents").exists());
        assert!(!settings.switch(&change).unwrap().unwrap().changed);
        change.change = ExtensionAction::Enable;
        change.project = None;
        assert!(settings.switch(&change).unwrap().unwrap().changed);
        let local = fs::read_to_string(path).unwrap();
        let global = fs::read_to_string(settings.global()).unwrap();
        assert!(local.contains("// project details"));
        assert!(!local.contains("\"note\""));
        assert!(!global.contains("\"note\""));
    }

    #[test]
    fn switches_survive_live_config_edits_and_a_manual_name_deny() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        fs::create_dir(&project).unwrap();
        let settings = Settings {
            home: tmp.path().to_owned(),
            folder: tmp.path().to_owned(),
        };
        let global = settings.global();
        fs::write(&global, r#"{"permission":{"skill":{"note":"deny"}}}"#).unwrap();
        let mut change = ExtensionChange {
            change: ExtensionAction::ProjectOnly,
            kind: ExtensionKind::Skill,
            name: "note".into(),
            project: Some(project.to_string_lossy().into_owned()),
            server: None,
            content: None,
            force: false,
        };
        assert!(settings.switch(&change).unwrap().unwrap().changed);
        let local = project.join("opencode.jsonc");
        let text = fs::read_to_string(&local).unwrap();
        assert!(!extension_edit::skill_denied(&text, "note").unwrap());
        // Remove the project allow by hand and add settings in both files.
        let outside = "{// unrelated global edit\n\"theme\": \"external\", \"permission\":{\"skill\":{\"note\":\"deny\"}}\n}";
        let inside = "{// unrelated project edit\n\"model\": \"external/model\"\n}";
        fs::write(&global, outside).unwrap();
        fs::write(&local, inside).unwrap();

        let mut other = change.clone();
        other.name = "other".into();
        other.change = ExtensionAction::Disable;
        other.project = None;
        assert!(settings.switch(&other).unwrap().unwrap().changed);
        change.change = ExtensionAction::Enable;
        change.project = None;
        assert!(settings.switch(&change).unwrap().unwrap().changed);
        assert!(!settings.switch(&change).unwrap().unwrap().changed);

        assert_eq!(fs::read_to_string(&local).unwrap(), inside);
        let text = fs::read_to_string(&global).unwrap();
        assert!(text.contains("// unrelated global edit\n\"theme\": \"external\""));
        assert!(!extension_edit::skill_denied(&text, "note").unwrap());
        assert!(extension_edit::skill_denied(&text, "other").unwrap());

        let manually_off = (extension_edit::SKILL_EDITOR.render)(
            &text,
            "manual",
            &Rule::DenyName,
            crate::adapters::skill_scope::Patch::Apply,
        )
        .unwrap();
        fs::write(&global, manually_off).unwrap();
        change.name = "manual".into();
        assert!(settings.switch(&change).unwrap().unwrap().changed);
        assert!(!settings.switch(&change).unwrap().unwrap().changed);
        assert!(
            !extension_edit::skill_denied(&fs::read_to_string(global).unwrap(), "manual").unwrap()
        );
    }
}
