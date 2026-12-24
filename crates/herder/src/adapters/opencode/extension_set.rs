//! Attaches, detaches and switches MCP servers and skills of an OpenCode instance.
//!
//! OpenCode forgets a server added through its API at the next reload, so the change goes
//! into its files; OpenCode notices them by itself. The answer is what OpenCode shows then.
use super::{
    connection::OpenCodeConnection,
    extension_edit::{Edit, EditError, edit, server_json},
    extension_files::Files,
    extensions::{self, ExtensionReadError, Place},
};
use crate::{
    adapters::ahap_contract::{Extension, ExtensionOutcome, ExtensionReceipt},
    domain::{
        extension_change::{ExtensionAction, ExtensionChange},
        extensions::{ExtensionKind, ExtensionScope},
    },
};
use serde_json::Value;
use std::{io, path::PathBuf, time::Duration};
use tokio::{sync::Mutex, time::Instant};

/// Must end before the 20 seconds an adapter call may take. A local server that still
/// downloads itself then is `not_confirmed`; the same call later tells how it ended.
const CONFIRM: Duration = Duration::from_secs(12);
/// OpenCode needs a moment to notice the file; until then it shows the previous state.
const NOTICE: Duration = Duration::from_secs(1);

/// One change of files at a time. Edits by people are caught when the file is replaced.
static WRITER: Mutex<()> = Mutex::const_new(());

/// Configs that declare the server in this scope, from the lowest to the highest priority.
fn declaring<'a>(config: &'a Value, place: &Place, name: &str, scope: ExtensionScope) -> Vec<&'a str> {
    config
        .as_array()
        .into_iter()
        .flatten()
        .filter(|document| extensions::servers(document).any(|(declared, _)| declared == name))
        .filter_map(|document| document["path"].as_str())
        .filter(|path| extensions::scope(path, place) == scope)
        .collect()
}

/// Where OpenCode looks for a config of this folder; its own `mcp add` uses the same order.
fn config_files(folder: &str) -> [PathBuf; 4] {
    ["opencode.json", "opencode.jsonc", ".opencode/opencode.json", ".opencode/opencode.jsonc"]
        .map(|name| PathBuf::from(folder).join(name))
}

/// The folder of the scope: the project itself or the user's OpenCode settings.
fn scope_folder(place: &Place, scope: ExtensionScope) -> Option<String> {
    match scope {
        ExtensionScope::Project => Some(place.directory.to_owned()),
        _ => place.home.map(|home| format!("{home}/.config/opencode")),
    }
}

fn skill_file(folder: &str, scope: ExtensionScope, name: &str) -> PathBuf {
    let skills = if scope == ExtensionScope::Project { ".opencode/skills" } else { "skills" };
    PathBuf::from(folder).join(skills).join(name).join("SKILL.md")
}

/// Other harnesses read `.agents` and `.claude` too.
fn shared(path: &str) -> bool {
    path.contains("/.agents/") || path.contains("/.claude/")
}

fn refusal(error: EditError) -> &'static str {
    match error {
        EditError::Unreadable => "config_unreadable",
        EditError::NameTaken => "name_taken",
        EditError::NotFound => "not_found_in_scope",
    }
}

fn unwritable(error: io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::ResourceBusy => "config_changed_meanwhile",
        _ => "files_not_writable",
    }
}

/// What the current listing says about the change; `None` while OpenCode is still working on it.
fn verdict(change: &ExtensionChange, rows: &[Extension]) -> Option<ExtensionOutcome> {
    let scope = change.scope();
    let row = rows.iter().find(|row| row.kind == change.kind && row.name == change.name && row.scope == scope);
    match (change.change, row) {
        (ExtensionAction::Remove, None) => Some(ExtensionOutcome::Removed),
        (ExtensionAction::Remove, Some(_)) | (_, None) => None,
        (ExtensionAction::Disable, Some(row)) => (row.status == "disabled").then_some(ExtensionOutcome::Disabled),
        (_, Some(row)) => match row.status.as_str() {
            "connected" | "loaded" => Some(ExtensionOutcome::Working),
            "needs_auth" => Some(ExtensionOutcome::NeedsLogin),
            "failed" => Some(ExtensionOutcome::NotConnected),
            _ => None,
        },
    }
}

/// `None` instead of rows: OpenCode did not answer, so nothing is proven.
fn receipt(
    change: &ExtensionChange,
    changed: bool,
    rows: Option<&[Extension]>,
    written: Option<String>,
) -> ExtensionReceipt {
    let scope = change.scope();
    let row = rows.unwrap_or_default().iter().find(|row| row.kind == change.kind && row.name == change.name && row.scope == scope);
    ExtensionReceipt {
        outcome: rows.and_then(|rows| verdict(change, rows)).unwrap_or(ExtensionOutcome::NotConfirmed),
        changed,
        scope,
        status: row.map(|row| row.status.clone()),
        error: row.and_then(|row| row.error.clone()),
        source: written.or_else(|| row.and_then(|row| row.source.clone())),
    }
}

/// Files this change rewrites: `(path, previous text, new text)`.
type Rewrite = (PathBuf, Option<String>, String);

fn change_server(change: &ExtensionChange, config: &Value, place: &Place, files: &Files) -> Result<Vec<Rewrite>, &'static str> {
    let scope = change.scope();
    let mut targets: Vec<PathBuf> =
        declaring(config, place, &change.name, scope).into_iter().map(PathBuf::from).collect();
    let server = change.server.as_ref().map(server_json);
    let step = match (change.change, &server) {
        (ExtensionAction::Remove, _) => Edit::Remove,
        (ExtensionAction::Enable, _) => Edit::Enabled(true),
        (ExtensionAction::Disable, _) => Edit::Enabled(false),
        (ExtensionAction::Add, Some(server)) => Edit::Put { server, force: change.force },
        (ExtensionAction::Add, None) => return Err("server_required"),
    };
    // Only a removal has to clean every file; otherwise the last one wins in OpenCode too.
    if change.change != ExtensionAction::Remove && targets.len() > 1 {
        targets.drain(..targets.len() - 1);
    }
    if targets.is_empty() && change.change == ExtensionAction::Add {
        let folder = scope_folder(place, scope).ok_or("config_folder_unknown")?;
        let known = config_files(&folder);
        targets.push(known.iter().find(|path| path.is_file()).unwrap_or(&known[0]).clone());
    }
    if targets.is_empty() && change.change != ExtensionAction::Remove {
        return Err("not_found_in_scope");
    }
    let mut rewrites = Vec::new();
    for path in targets {
        let text = files.read(&path).map_err(|_| "config_unreadable")?;
        if let Some(next) = edit(text.as_deref().unwrap_or("{}\n"), &change.name, step).map_err(refusal)? {
            rewrites.push((path, text, next));
        }
    }
    Ok(rewrites)
}

fn change_skill(change: &ExtensionChange, place: &Place, rows: &[Extension], files: &Files) -> Result<Option<String>, &'static str> {
    let scope = change.scope();
    let current = rows
        .iter()
        .find(|row| row.name == change.name && row.scope == scope)
        .and_then(|row| row.source.clone());
    if let Some(path) = &current
        && !path.ends_with(&format!("/{}/SKILL.md", change.name))
    {
        return Err("skill_folder_not_recognized");
    }
    match change.change {
        ExtensionAction::Add => {
            let folder = scope_folder(place, scope).ok_or("config_folder_unknown")?;
            let path = current.map_or_else(|| skill_file(&folder, scope, &change.name), PathBuf::from);
            let content = change.content.as_deref().ok_or("content_required")?;
            let previous = files.read(&path).map_err(|_| "skill_unreadable")?;
            if previous.as_deref() == Some(content) {
                return Ok(None);
            }
            if previous.is_some() && !change.force {
                return Err("name_taken");
            }
            files.write(&path, previous.as_deref(), content).map_err(unwritable)?;
            Ok(Some(path.to_string_lossy().into_owned()))
        }
        ExtensionAction::Remove => {
            let Some(path) = current else { return Ok(None) };
            if shared(&path) && !change.force {
                return Err("shared_with_other_harnesses");
            }
            let folder = PathBuf::from(&path).parent().map(PathBuf::from).ok_or("skill_folder_not_recognized")?;
            files.put_away(&folder).map_err(unwritable)?;
            Ok(Some(path))
        }
        _ => Err("action_unsupported"),
    }
}

/// An error means that nothing was changed.
pub async fn apply(peer: &OpenCodeConnection, change: &ExtensionChange) -> Result<ExtensionReceipt, &'static str> {
    let unread = |error| match error {
        ExtensionReadError::ProjectNotFound => "project_not_found",
        ExtensionReadError::Unavailable => "source_unavailable",
    };
    let project = change.project.as_deref();
    let writer = WRITER.lock().await;
    let config = extensions::get(peer, "/api/config", project).await.map_err(unread)?;
    let place = extensions::place(&Value::Null, &config, project);
    let folder = scope_folder(&place, change.scope()).ok_or("config_folder_unknown")?;
    // The instance may live on another machine or behind another user.
    if project.is_some() && !PathBuf::from(&folder).is_dir() || !place.home.is_some_and(|home| PathBuf::from(home).is_dir()) {
        return Err("harness_files_not_on_this_host");
    }
    let files = Files::new(place.home.unwrap_or_default());
    let written = match change.kind {
        ExtensionKind::Mcp => {
            let mut last = None;
            for (path, previous, next) in change_server(change, &config, &place, &files)? {
                match files.write(&path, previous.as_deref(), &next) {
                    Ok(()) => last = Some(path.to_string_lossy().into_owned()),
                    // The listing below tells that a part of the change is missing.
                    Err(_) if last.is_some() => break,
                    Err(error) => return Err(unwritable(error)),
                }
            }
            last
        }
        ExtensionKind::Skill => {
            let rows = extensions::list(peer, &[change.kind], project).await.map_err(unread)?;
            change_skill(change, &place, &rows, &files)?
        }
    };
    drop(writer);
    let changed = written.is_some();
    if changed {
        tokio::time::sleep(NOTICE).await;
    }
    let deadline = Instant::now() + CONFIRM;
    loop {
        let listed = extensions::list(peer, &[change.kind], project).await;
        let late = Instant::now() >= deadline;
        match listed {
            Ok(rows) if late || verdict(change, &rows).is_some() => {
                return Ok(receipt(change, changed, Some(&rows), written));
            }
            Err(_) if late => return Ok(receipt(change, changed, None, written)),
            _ => {}
        }
        tokio::time::sleep(NOTICE).await;
    }
}

#[cfg(test)]
#[path = "extension_set_tests.rs"]
mod tests;
