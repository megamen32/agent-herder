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

type Document = Result<Option<Value>, ()>;

enum ClaudePlugin<'a> {
    Invalid,
    Herder {
        enabled: bool,
        // Missing observation means the listing had no usable install path.
        manifest_current: Option<bool>,
    },
    Foreign {
        id: &'a str,
        enabled: bool,
        documents: [Document; 2],
    },
}

fn claude_inventory(plugins: Vec<ClaudePlugin<'_>>, settings: Vec<Document>) -> Inventory {
    let mut incomplete = false;
    let mut foreign = Vec::new();
    let mut own_enabled = None;
    let mut current = false;
    for plugin in plugins {
        match plugin {
            ClaudePlugin::Invalid => incomplete = true,
            ClaudePlugin::Herder {
                enabled,
                manifest_current,
            } => {
                own_enabled = Some(own_enabled.unwrap_or(false) || enabled);
                current |= enabled && manifest_current == Some(true);
                incomplete |= manifest_current.is_none();
            }
            ClaudePlugin::Foreign {
                id,
                enabled,
                documents,
            } => {
                let approval = if enabled {
                    Approval::NoApprovalNeeded
                } else {
                    Approval::Unknown
                };
                for document in documents {
                    match document {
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
        }
    }
    for document in settings {
        match document {
            Ok(Some(doc)) => foreign.extend(claude_entries(&doc, None, Approval::NoApprovalNeeded)),
            Ok(None) => {}
            Err(()) => incomplete = true,
        }
    }
    let installation = match own_enabled {
        None => Installation::Missing,
        Some(false) => Installation::Disabled,
        Some(true) if current => Installation::NoApprovalNeeded,
        Some(true) => Installation::NeedsUpdate,
    };
    Inventory {
        installation,
        foreign,
        incomplete,
    }
}

fn read_document(path: &Path) -> Document {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|_| ()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

/// Only the protected owner profile supplies these paths, never the browser.
pub struct ClaudeProfile {
    executable: PathBuf,
    path: String,
    home: PathBuf,
    config: PathBuf,
    cwd: PathBuf,
}

impl ClaudeProfile {
    pub fn from_settings(home: &Path, cwd: &Path, env: &BTreeMap<String, String>) -> Self {
        let path = |key| env.get(key).filter(|s| !s.is_empty()).map(PathBuf::from);
        Self {
            executable: path("CLAUDE_BIN").unwrap_or_else(|| PathBuf::from("claude")),
            path: env
                .get("PATH")
                .cloned()
                .unwrap_or_else(|| "/usr/bin:/bin".into()),
            home: home.to_owned(),
            config: path("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude")),
            cwd: path("CLAUDE_CWD").unwrap_or_else(|| cwd.to_owned()),
        }
    }

    pub async fn read(&self) -> Option<Inventory> {
        let mut command = Command::new(&self.executable);
        command
            .env_clear()
            .env("PATH", &self.path)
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
    let plugins = listing
        .as_array()?
        .iter()
        .map(|plugin| {
            let id = plugin["id"].as_str();
            let root = plugin["installPath"]
                .as_str()
                .map(Path::new)
                .filter(|p| p.is_absolute());
            let enabled = plugin["enabled"] == true;
            match (id, root) {
                (Some(proof::PLUGIN), root) => ClaudePlugin::Herder {
                    enabled,
                    manifest_current: root.map(|root| enabled && proof::same_manifest(root)),
                },
                (Some(id), Some(root)) => ClaudePlugin::Foreign {
                    id,
                    enabled,
                    documents: ["hooks/hooks.json", ".claude-plugin/plugin.json"]
                        .map(|file| read_document(&root.join(file))),
                },
                _ => ClaudePlugin::Invalid,
            }
        })
        .collect();
    let mut files = Profile::Claude.files(profile);
    files.extend(Profile::Claude.files(&cwd.join(".claude")));
    files.sort();
    files.dedup();
    let settings = files.iter().map(|file| read_document(file)).collect();
    Some(claude_inventory(plugins, settings))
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
        assert_eq!(defaults.path, "/usr/bin:/bin");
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
    fn claude_inventory_decides_installation_from_observations() {
        let own = |enabled, manifest_current| ClaudePlugin::Herder {
            enabled,
            manifest_current,
        };
        for (case, plugins, installation, incomplete) in [
            ("absent", vec![], Installation::Missing, false),
            (
                "malformed listing entry",
                vec![ClaudePlugin::Invalid],
                Installation::Missing,
                true,
            ),
            (
                "disabled",
                vec![own(false, Some(false))],
                Installation::Disabled,
                false,
            ),
            (
                "stale",
                vec![own(true, Some(false))],
                Installation::NeedsUpdate,
                false,
            ),
            (
                "no usable install path",
                vec![own(true, None)],
                Installation::NeedsUpdate,
                true,
            ),
            (
                "one enabled manifest matches",
                vec![
                    own(false, Some(false)),
                    own(true, Some(false)),
                    own(true, Some(true)),
                ],
                Installation::NoApprovalNeeded,
                false,
            ),
        ] {
            assert_eq!(
                claude_inventory(plugins, vec![]),
                Inventory {
                    installation,
                    foreign: vec![],
                    incomplete
                },
                "{case}",
            );
        }
    }

    #[test]
    fn claude_inventory_reports_visible_hooks_and_incomplete_reads() {
        let doc = || json!({"hooks":{"Stop":[{"hooks":[{"command":"secret"}]}]}});
        let hook = |owner: Option<&str>, approval| ForeignHook {
            event: "Stop".into(),
            owner: owner.map(str::to_owned),
            approval,
        };
        use Approval::{NoApprovalNeeded, Unknown};
        for (case, enabled, documents, settings, foreign, incomplete) in [
            (
                "both plugin documents and owner settings contribute",
                true,
                [Ok(Some(doc())), Ok(Some(doc()))],
                vec![Ok(Some(doc())), Ok(None)],
                vec![
                    hook(Some("memory@tools"), NoApprovalNeeded),
                    hook(Some("memory@tools"), NoApprovalNeeded),
                    hook(None, NoApprovalNeeded),
                ],
                false,
            ),
            (
                "disabled plugin is visible; a referenced file makes inventory partial",
                false,
                [
                    Ok(Some(doc())),
                    Ok(Some(json!({"hooks":"./elsewhere.json"}))),
                ],
                vec![],
                vec![hook(Some("memory@tools"), Unknown)],
                true,
            ),
            (
                "plugin file error does not hide owner settings",
                true,
                [Err(()), Ok(None)],
                vec![Ok(Some(doc()))],
                vec![hook(None, NoApprovalNeeded)],
                true,
            ),
            (
                "settings error does not hide foreign hook",
                true,
                [Ok(Some(doc())), Ok(None)],
                vec![Err(())],
                vec![hook(Some("memory@tools"), NoApprovalNeeded)],
                true,
            ),
        ] {
            assert_eq!(
                claude_inventory(
                    vec![ClaudePlugin::Foreign {
                        id: "memory@tools",
                        enabled,
                        documents
                    }],
                    settings,
                ),
                Inventory {
                    installation: Installation::Missing,
                    foreign,
                    incomplete
                },
                "{case}",
            );
        }
    }
}
