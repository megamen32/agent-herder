//! Which file holds what, what a listing shows and what a change writes. Text in, text out.
use super::{clipped, codex_toml, zcode_json, FileHarness, Harness, Server};
use crate::{
    adapters::{
        ahap_contract::{Extension, ExtensionOutcome, ExtensionReceipt},
        opencode::extension_edit::{Edit, EditError},
    },
    domain::{
        extension_change::{ExtensionAction, ExtensionChange},
        extensions::{ExtensionKind, ExtensionScope},
    },
};
use std::path::{Path, PathBuf};

/// The config of a scope: the project's own or the user's.
pub fn config_path(files: &FileHarness, project: Option<&str>) -> PathBuf {
    match (files.harness, project) {
        (Harness::Codex, Some(project)) => Path::new(project).join(".codex/config.toml"),
        (Harness::Codex, None) => files.config_home.join("config.toml"),
        (Harness::Zcode, Some(project)) => Path::new(project).join(".zcode/config.json"),
        (Harness::Zcode, None) => files.config_home.join(".zcode/cli/config.json"),
    }
}

/// Folders the harness reads skills from, highest priority first; a new skill goes into the first.
pub fn skill_roots(files: &FileHarness, project: Option<&str>) -> Vec<PathBuf> {
    let shared = |base: &Path| base.join(".agents/skills");
    match (files.harness, project) {
        (Harness::Codex, Some(project)) => vec![shared(Path::new(project))],
        (Harness::Codex, None) => vec![files.config_home.join("skills"), shared(&files.home)],
        (Harness::Zcode, Some(project)) => vec![
            Path::new(project).join(".zcode/skills"),
            shared(Path::new(project)),
        ],
        (Harness::Zcode, None) => {
            vec![files.config_home.join(".zcode/skills"), shared(&files.home)]
        }
    }
}

/// Everything read from one scope.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seen {
    pub config: PathBuf,
    /// `None`: the file does not exist.
    pub text: Option<String>,
    /// `SKILL.md` files in the order of `skill_roots`.
    pub skills: Vec<(PathBuf, String)>,
}

fn servers(harness: Harness, text: &str) -> Result<Vec<Server>, EditError> {
    match harness {
        Harness::Codex => codex_toml::servers(text),
        Harness::Zcode => zcode_json::servers(text),
    }
}

/// `description` of the YAML header, if the file has one.
fn description(text: &str) -> Option<String> {
    let header = text.strip_prefix("---")?.split_once("\n---")?.0;
    let header: serde_json::Value = serde_yaml_ng::from_str(header).ok()?;
    header["description"].as_str().map(clipped)
}

/// The rows of one scope. Of two skills with one name only the first one counts, as in the harness.
pub fn rows(
    harness: Harness,
    scope: ExtensionScope,
    seen: &Seen,
    kinds: &[ExtensionKind],
) -> Result<Vec<Extension>, &'static str> {
    let mut rows = Vec::new();
    if kinds.contains(&ExtensionKind::Mcp) {
        let declared = servers(harness, seen.text.as_deref().unwrap_or_default())
            .map_err(|_| "config_unreadable")?;
        let source = seen.config.to_string_lossy();
        rows.extend(declared.into_iter().map(|server| {
            Extension {
            kind: ExtensionKind::Mcp,
            name: server.name,
            scope,
                status: if server.enabled {
                    "configured"
                } else {
                    "disabled"
                }
                .to_owned(),
            error: None,
            transport: Some(server.transport.to_owned()),
            target: server.target,
            source: Some(source.clone().into_owned()),
            description: None,
                project: None,
            }
        }));
    }
    if kinds.contains(&ExtensionKind::Skill) {
        for (path, text) in &seen.skills {
            let Some(name) = path
                .parent()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy())
            else {
                continue;
            };
            if rows.iter().any(|row: &Extension| {
                row.kind == ExtensionKind::Skill && row.name.as_str() == name.as_ref()
            }) {
                continue;
            }
            rows.push(Extension {
                kind: ExtensionKind::Skill,
                name: name.to_string(),
                scope,
                status: if seen.text.as_deref().is_some_and(|text| {
                    codex_toml::skill_disabled(text, name.as_ref()).unwrap_or(false)
                }) {
                    "disabled"
                } else {
                    "installed"
                }
                .to_owned(),
                error: None,
                transport: None,
                target: None,
                source: Some(path.to_string_lossy().into_owned()),
                description: description(text),
                project: None,
            });
        }
    }
    Ok(rows)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Nothing,
    Write {
        path: PathBuf,
        previous: Option<String>,
        next: String,
    },
    /// The whole folder of a skill goes to herder's backups.
    PutAway(PathBuf),
}

fn refusal(error: EditError) -> &'static str {
    match error {
        EditError::Unreadable => "config_unreadable",
        EditError::NameTaken => "name_taken",
        EditError::NotFound => "not_found_in_scope",
        EditError::PermissionRuleUnoverridable => "permission_rule_unoverridable",
    }
}

/// The new text of the scope's config, or why there is none.
pub fn server_step(
    harness: Harness,
    config: &Path,
    text: Option<&str>,
    change: &ExtensionChange,
) -> Result<Step, &'static str> {
    let server = match (harness, &change.server) {
        (Harness::Codex, Some(server)) => {
            codex_toml::check(server)?;
            Some(codex_toml::server_json(server))
        }
        (Harness::Zcode, Some(server)) => Some(zcode_json::server_json(server)),
        (_, None) => None,
    };
    let edit = match (change.change, &server) {
        (ExtensionAction::Add, Some(server)) => Edit::Put {
            server,
            force: change.force,
        },
        (ExtensionAction::Add, None) => return Err("server_required"),
        (ExtensionAction::Remove, _) => Edit::Remove,
        (ExtensionAction::Enable, _) => Edit::Enabled(true),
        (ExtensionAction::Disable, _) => Edit::Enabled(false),
        (ExtensionAction::ProjectOnly, _) => return Err("action_unsupported"),
    };
    let next = match harness {
        Harness::Codex => codex_toml::edit(text.unwrap_or_default(), &change.name, edit),
        Harness::Zcode => zcode_json::edit(text.unwrap_or("{}\n"), &change.name, edit),
    }
    .map_err(refusal)?;
    Ok(match next {
        Some(next) => Step::Write {
            path: config.to_owned(),
            previous: text.map(str::to_owned),
            next,
        },
        None => Step::Nothing,
    })
}

/// `found`: the skill's `SKILL.md` in the scope, with its text.
pub fn skill_step(
    roots: &[PathBuf],
    found: Option<(&Path, &str)>,
    change: &ExtensionChange,
) -> Result<Step, &'static str> {
    let first = roots.first().ok_or("config_folder_unknown")?;
    match (change.change, found) {
        (ExtensionAction::Add, found) => {
            let content = change.content.as_deref().ok_or("content_required")?;
            match found {
                Some((_, text)) if text == content => Ok(Step::Nothing),
                Some(_) if !change.force => Err("name_taken"),
                Some((path, text)) => Ok(Step::Write {
                    path: path.to_owned(),
                    previous: Some(text.to_owned()),
                    next: content.to_owned(),
                }),
                None => Ok(Step::Write {
                    path: first.join(&change.name).join("SKILL.md"),
                    previous: None,
                    next: content.to_owned(),
                }),
            }
        }
        (ExtensionAction::Remove, None) => Ok(Step::Nothing),
        // Other harnesses read the shared folder too; the harness's own folder is safe to clean.
        (ExtensionAction::Remove, Some((path, _))) if !path.starts_with(first) && !change.force => {
            Err("shared_with_other_harnesses")
        }
        (ExtensionAction::Remove, Some((path, _))) => path
            .parent()
            .map(|folder| Step::PutAway(folder.to_owned()))
            .ok_or("skill_folder_not_recognized"),
        _ => Err("action_unsupported"),
    }
}

/// What the files say after the change. A harness reads its files when a session starts, so an
/// added or switched-on entry is `not_confirmed` until one does; its `status` tells the file is right.
pub fn receipt(
    change: &ExtensionChange,
    changed: bool,
    rows: &[Extension],
    written: Option<String>,
) -> ExtensionReceipt {
    let scope = change.scope();
    let row = rows
        .iter()
        .find(|row| row.kind == change.kind && row.name == change.name && row.scope == scope);
    let outcome = match (change.change, row) {
        (ExtensionAction::Remove, None) => ExtensionOutcome::Removed,
        (ExtensionAction::Disable, Some(row)) if row.status == "disabled" => {
            ExtensionOutcome::Disabled
        }
        _ => ExtensionOutcome::NotConfirmed,
    };
    ExtensionReceipt {
        outcome,
        changed,
        scope,
        status: row.map(|row| row.status.clone()),
        error: None,
        source: written.or_else(|| row.and_then(|row| row.source.clone())),
        login: None,
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
