//! Read-only hook inventory. Never return command text, arguments, or paths.
use super::{legacy, migration::proof, Profile};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use tokio::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Installation {
    Unknown,
    Missing,
    Disabled,
    NeedsApproval,
    NeedsUpdate,
    Confirmed,
    NoApprovalNeeded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    Confirmed,
    NotConfirmed,
    NoApprovalNeeded,
    Unknown,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignHook {
    pub event: String,
    /// Absent for an entry in the user's own settings.
    pub owner: Option<String>,
    pub approval: Approval,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub installation: Installation,
    pub foreign: Vec<ForeignHook>,
    pub incomplete: bool,
}

fn codex_approval(hook: &Value) -> Approval {
    match hook["trustStatus"].as_str() {
        Some("trusted") => Approval::Confirmed,
        Some("untrusted" | "modified") => Approval::NotConfirmed,
        _ => Approval::Unknown,
    }
}

pub fn supported(harness: &str) -> bool {
    matches!(harness, "codex" | "claude" | "claude-code" | "claude_code")
}

pub fn read_codex(listing: &Value) -> Option<Inventory> {
    let current = proof::codex_root(listing).is_some_and(|root| proof::same_manifest(&root));
    codex(listing, current)
}

fn codex(listing: &Value, current: bool) -> Option<Inventory> {
    let [entry] = listing["data"].as_array()?.as_slice() else {
        return None;
    };
    let hooks = entry["hooks"].as_array()?;
    let incomplete = !entry["errors"].as_array()?.is_empty();
    let own: Vec<_> = hooks
        .iter()
        .filter(|hook| hook["pluginId"] == proof::PLUGIN)
        .collect();
    // A partial inventory is not evidence that the owner's hook is absent or untrusted.
    let installation = if incomplete {
        Installation::Unknown
    } else if own.is_empty() {
        Installation::Missing
    } else if own.iter().all(|hook| hook["enabled"] == false) {
        Installation::Disabled
    } else if own
        .iter()
        .any(|hook| codex_approval(hook) != Approval::Confirmed)
    {
        Installation::NeedsApproval
    } else if current {
        Installation::Confirmed
    } else {
        Installation::NeedsUpdate
    };
    let foreign = hooks
        .iter()
        .filter(|hook| hook["pluginId"] != proof::PLUGIN)
        .filter_map(|hook| {
            Some(ForeignHook {
                event: hook["eventName"].as_str()?.to_owned(),
                owner: hook["pluginId"].as_str().map(str::to_owned),
                approval: codex_approval(hook),
            })
        })
        .collect();
    Some(Inventory {
        installation,
        foreign,
        incomplete,
    })
}

fn claude_installation(plugins: &[Value], current: bool) -> Installation {
    let own: Vec<_> = plugins
        .iter()
        .filter(|plugin| plugin["id"] == proof::PLUGIN)
        .collect();
    if own.is_empty() {
        Installation::Missing
    } else if !own.iter().any(|plugin| plugin["enabled"] == true) {
        Installation::Disabled
    } else if current {
        Installation::NoApprovalNeeded
    } else {
        Installation::NeedsUpdate
    }
}

fn claude_entries(document: &Value, owner: Option<&str>, approval: Approval) -> Vec<ForeignHook> {
    document["hooks"]
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(event, _)| {
            legacy::entries(document, event).map(move |_| ForeignHook {
                event: event.clone(),
                owner: owner.map(str::to_owned),
                approval,
            })
        })
        .collect()
}

fn read_document(path: &Path) -> Result<Option<Value>, ()> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|_| ()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

/// Only the protected owner profile supplies these paths, never the browser.
pub struct ClaudeProfile {
    executable: PathBuf,
    home: PathBuf,
    config: PathBuf,
    cwd: PathBuf,
}

impl ClaudeProfile {
    pub fn from_settings(home: &Path, cwd: &Path, env: &BTreeMap<String, String>) -> Self {
        let path = |key| env.get(key).filter(|s| !s.is_empty()).map(PathBuf::from);
        Self {
            executable: path("CLAUDE_BIN").unwrap_or_else(|| PathBuf::from("claude")),
            home: home.to_owned(),
            config: path("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude")),
            cwd: path("CLAUDE_CWD").unwrap_or_else(|| cwd.to_owned()),
        }
    }

    pub async fn read(&self) -> Option<Inventory> {
        let mut command = Command::new(&self.executable);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("CLAUDE_CONFIG_DIR", &self.config)
            .current_dir(&self.cwd);
        let listing = proof::claude_list(&mut command).await.ok()?;
        let config = self.config.clone();
        let cwd = self.cwd.clone();
        tokio::task::spawn_blocking(move || read_claude(&listing, &config, &cwd))
            .await
            .ok()
            .flatten()
    }
}

fn read_claude(listing: &Value, profile: &Path, cwd: &Path) -> Option<Inventory> {
    let plugins = listing.as_array()?;
    let mut incomplete = false;
    let mut foreign = Vec::new();
    let mut current = false;
    for plugin in plugins {
        let Some(id) = plugin["id"].as_str() else {
            incomplete = true;
            continue;
        };
        let Some(root) = plugin["installPath"]
            .as_str()
            .map(Path::new)
            .filter(|p| p.is_absolute())
        else {
            incomplete = true;
            continue;
        };
        let enabled = plugin["enabled"] == true;
        if id == proof::PLUGIN {
            current |= enabled && proof::same_manifest(root);
            continue;
        }
        let approval = if enabled {
            Approval::NoApprovalNeeded
        } else {
            Approval::Unknown
        };
        for file in ["hooks/hooks.json", ".claude-plugin/plugin.json"] {
            match read_document(&root.join(file)) {
                Ok(Some(doc)) => {
                    // Inline settings and the default file can both declare handlers.
                    foreign.extend(claude_entries(&doc, Some(id), approval));
                    incomplete |= doc["hooks"].is_string() || doc["hooks"].is_array();
                }
                Ok(None) => {}
                Err(()) => incomplete = true,
            }
        }
    }
    let mut files = Profile::Claude.files(profile);
    files.extend(Profile::Claude.files(&cwd.join(".claude")));
    files.sort();
    files.dedup();
    for file in files {
        match read_document(&file) {
            Ok(Some(doc)) => foreign.extend(claude_entries(&doc, None, Approval::NoApprovalNeeded)),
            Ok(None) => {}
            Err(()) => incomplete = true,
        }
    }
    Some(Inventory {
        installation: claude_installation(plugins, current),
        foreign,
        incomplete,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_two_plugin_harnesses_are_probed() {
        assert!(supported("codex"));
        assert!(supported("claude"));
        assert!(!supported("opencode"));
        assert!(!supported("chatgpt"));
    }

    #[test]
    fn codex_reports_approval_and_never_reveals_command_or_path() {
        let mut listing = json!({"data":[{"errors":[],"hooks":[
            {"eventName":"stop","pluginId":proof::PLUGIN,"trustStatus":"modified","enabled":true},
            {"eventName":"preToolUse","pluginId":"graphify@tools","trustStatus":"trusted","command":"secret"},
            {"eventName":"stop","sourcePath":"/private","trustStatus":"untrusted"},
            {"eventName":"sessionStart"}
        ]}]});
        let view = codex(&listing, false).unwrap();
        assert_eq!(view.installation, Installation::NeedsApproval);
        assert_eq!(
            view.foreign.iter().map(|h| h.approval).collect::<Vec<_>>(),
            [
                Approval::Confirmed,
                Approval::NotConfirmed,
                Approval::Unknown
            ]
        );
        assert_eq!(view.foreign[0].owner.as_deref(), Some("graphify@tools"));
        assert_eq!(view.foreign[1].owner, None);
        assert!(!serde_json::to_string(&view).unwrap().contains("secret"));
        assert!(!serde_json::to_string(&view).unwrap().contains("/private"));
        listing["data"][0]["errors"] = json!(["partial"]);
        let partial = codex(&listing, false).unwrap();
        assert_eq!(partial.installation, Installation::Unknown);
        assert!(partial.incomplete);
        assert_eq!(partial.foreign.len(), 3);
    }

    #[test]
    fn claude_inventory_is_bound_to_the_owner_profile() {
        let home = Path::new("/owner");
        let cwd = Path::new("/project");
        let defaults = ClaudeProfile::from_settings(home, cwd, &BTreeMap::new());
        assert_eq!(defaults.config, home.join(".claude"));
        assert_eq!(defaults.cwd, cwd);
        let configured = ClaudeProfile::from_settings(
            home,
            cwd,
            &BTreeMap::from([
                ("CLAUDE_CONFIG_DIR".into(), "/special/config".into()),
                ("CLAUDE_BIN".into(), "/opt/claude".into()),
                ("CLAUDE_CWD".into(), "/another/project".into()),
            ]),
        );
        assert_eq!(configured.config, Path::new("/special/config"));
        assert_eq!(configured.executable, Path::new("/opt/claude"));
        assert_eq!(configured.cwd, Path::new("/another/project"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_inventory_runs_executable_from_profile_path() {
        use std::{fs, os::unix::fs::PermissionsExt};

        let profile_dir = tempfile::tempdir().unwrap();
        let root = profile_dir.path();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        let executable = bin.join("claude");
        fs::write(
            &executable,
            r#"#!/bin/sh
[ "$*" = "plugin list --json" ] || exit 1
: > ran-profile-claude
printf '%s\n' '[]'
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let profile = ClaudeProfile::from_settings(
            root,
            root,
            &BTreeMap::from([("PATH".into(), bin.to_str().unwrap().into())]),
        );

        assert_eq!(
            profile.read().await,
            Some(Inventory {
                installation: Installation::Missing,
                foreign: vec![],
                incomplete: false,
            })
        );
        assert!(root.join("ran-profile-claude").is_file());
    }

    #[test]
    fn claude_uses_the_installed_manifest_and_has_no_approval_button() {
        assert_eq!(claude_installation(&[], false), Installation::Missing);
        let mut plugins = [json!({"id":proof::PLUGIN,"enabled":false})];
        assert_eq!(claude_installation(&plugins, false), Installation::Disabled);
        plugins[0]["enabled"] = json!(true);
        assert_eq!(
            claude_installation(&plugins, false),
            Installation::NeedsUpdate
        );
        assert_eq!(
            claude_installation(&plugins, true),
            Installation::NoApprovalNeeded
        );
        let entries = claude_entries(
            &json!({"hooks":{"Stop":[{"hooks":[{"command":"secret"}]}]}}),
            Some("memory@tools"),
            Approval::NoApprovalNeeded,
        );
        assert_eq!(
            entries,
            [ForeignHook {
                event: "Stop".into(),
                owner: Some("memory@tools".into()),
                approval: Approval::NoApprovalNeeded
            }]
        );
    }
}
