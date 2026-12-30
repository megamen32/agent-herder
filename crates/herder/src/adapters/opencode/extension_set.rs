//! Attaches, detaches and switches MCP servers and skills of an OpenCode instance.
//!
//! OpenCode forgets a server added through its API at the next reload, so the change goes
//! into its files; OpenCode notices them by itself. The answer is what OpenCode shows then.
use super::{
    connection::OpenCodeConnection,
    extension_edit::{edit, server_json, Edit, EditError},
    extension_files::Files,
    extensions::{self, ExtensionReadError, Place},
};
use crate::{
    adapters::{
        ahap_contract::{Extension, ExtensionOutcome, ExtensionReceipt},
        ahap_dispatch::local_extensions,
        skill_scope::finish_batch,
    },
    domain::{
        extension_change::{plan_change, ExtensionAction, ExtensionChange},
        extensions::{ExtensionCaps, ExtensionKind, ExtensionScope},
    },
};
use reqwest::Url;
use serde_json::Value;
use std::{
    io,
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    sync::Mutex,
    time::{sleep, timeout, timeout_at, Instant},
};

/// The whole call must end before the 20 seconds an adapter call may take. A local server
/// that still downloads itself then is `not_confirmed`; the same call later tells the end.
const CONFIRM: Duration = Duration::from_secs(16);
const PREPARE: Duration = Duration::from_secs(10);
/// OpenCode needs a moment to notice the file; until then it shows the previous state.
const NOTICE: Duration = Duration::from_secs(1);

/// One change of files at a time. Edits by people are caught when the file is replaced.
static WRITER: Mutex<()> = Mutex::const_new(());

/// Configs that declare the server in this scope, from the lowest to the highest priority.
fn declaring<'a>(
    config: &'a Value,
    place: &Place,
    name: &str,
    scope: ExtensionScope,
) -> Vec<&'a str> {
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
    [
        "opencode.json",
        "opencode.jsonc",
        ".opencode/opencode.json",
        ".opencode/opencode.jsonc",
    ]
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
    let skills = if scope == ExtensionScope::Project {
        ".opencode/skills"
    } else {
        "skills"
    };
    PathBuf::from(folder)
        .join(skills)
        .join(name)
        .join("SKILL.md")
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
        EditError::PermissionRuleUnoverridable => "permission_rule_unoverridable",
    }
}

fn unwritable(error: io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::ResourceBusy => "config_changed_meanwhile",
        _ => "files_not_writable",
    }
}

fn row<'a>(change: &ExtensionChange, rows: &'a [Extension]) -> Option<&'a Extension> {
    let scope = change.scope();
    rows.iter()
        .find(|row| row.kind == change.kind && row.name == change.name && row.scope == scope)
}

/// What the current listing says about the change; `None` while OpenCode is still working on it.
fn verdict(change: &ExtensionChange, rows: &[Extension]) -> Option<ExtensionOutcome> {
    match (change.change, row(change, rows)) {
        (ExtensionAction::Remove, None) => Some(ExtensionOutcome::Removed),
        (ExtensionAction::Remove, Some(_)) | (_, None) => None,
        (ExtensionAction::Disable, Some(row)) => {
            (row.status == "disabled").then_some(ExtensionOutcome::Disabled)
        }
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
    let row = row(change, rows.unwrap_or_default());
    ExtensionReceipt {
        outcome: rows
            .and_then(|rows| verdict(change, rows))
            .unwrap_or(ExtensionOutcome::NotConfirmed),
        changed,
        scope,
        status: row.map(|row| row.status.clone()),
        error: row.and_then(|row| row.error.clone()),
        source: written.or_else(|| row.and_then(|row| row.source.clone())),
        login: None,
    }
}

/// A file as it was read; `None` when it does not exist.
type Seen = (PathBuf, Option<String>);
/// Files this change rewrites: `(path, previous text, new text)`.
type Rewrite = (PathBuf, Option<String>, String);

/// Configs to edit. `existing` are the files of the scope's folder that are already there.
fn server_targets(
    action: ExtensionAction,
    declaring: &[&str],
    folder: &str,
    existing: &[PathBuf],
) -> Result<Vec<PathBuf>, &'static str> {
    match (action, declaring) {
        (ExtensionAction::Remove, all) => Ok(all.iter().map(PathBuf::from).collect()),
        // Only a removal has to clean every file; otherwise the last one wins in OpenCode too.
        (_, [.., last]) => Ok(vec![PathBuf::from(last)]),
        (ExtensionAction::Add, []) => Ok(vec![existing
            .first()
            .cloned()
            .unwrap_or_else(|| config_files(folder)[0].clone())]),
        _ => Err("not_found_in_scope"),
    }
}

fn server_rewrites(
    change: &ExtensionChange,
    seen: Vec<Seen>,
) -> Result<Vec<Rewrite>, &'static str> {
    let server = change.server.as_ref().map(server_json);
    let step = match (change.change, &server) {
        (ExtensionAction::Remove, _) => Edit::Remove,
        (ExtensionAction::Enable, _) => Edit::Enabled(true),
        (ExtensionAction::Disable, _) => Edit::Enabled(false),
        (ExtensionAction::ProjectOnly, _) => return Err("action_unsupported"),
        (ExtensionAction::Add, Some(server)) => Edit::Put {
            server,
            force: change.force,
        },
        (ExtensionAction::Add, None) => return Err("server_required"),
    };
    let mut rewrites = Vec::new();
    for (path, text) in seen {
        if let Some(next) =
            edit(text.as_deref().unwrap_or("{}\n"), &change.name, step).map_err(refusal)?
        {
            rewrites.push((path, text, next));
        }
    }
    Ok(rewrites)
}

#[derive(Debug, PartialEq)]
enum SkillStep {
    Nothing,
    Write(Rewrite),
    /// The whole folder of the skill goes to the backups.
    PutAway(PathBuf),
}

/// The file of a skill: where OpenCode found it, or where a new one goes.
fn skill_target(
    change: &ExtensionChange,
    folder: &str,
    found: Option<&str>,
) -> Result<PathBuf, &'static str> {
    match found {
        Some(path) if path.ends_with(&format!("/{}/SKILL.md", change.name)) => {
            Ok(PathBuf::from(path))
        }
        Some(_) => Err("skill_folder_not_recognized"),
        None => Ok(skill_file(folder, change.scope(), &change.name)),
    }
}

fn skill_step(
    change: &ExtensionChange,
    found: bool,
    (path, text): Seen,
) -> Result<SkillStep, &'static str> {
    match change.change {
        ExtensionAction::Add => {
            let content = change.content.as_deref().ok_or("content_required")?;
            match &text {
                Some(text) if text == content => Ok(SkillStep::Nothing),
                Some(_) if !change.force => Err("name_taken"),
                _ => Ok(SkillStep::Write((path, text, content.to_owned()))),
            }
        }
        ExtensionAction::Remove if !found => Ok(SkillStep::Nothing),
        ExtensionAction::Remove if shared(&path.to_string_lossy()) && !change.force => {
            Err("shared_with_other_harnesses")
        }
        ExtensionAction::Remove => path
            .parent()
            .map(|folder| SkillStep::PutAway(folder.to_owned()))
            .ok_or("skill_folder_not_recognized"),
        _ => Err("action_unsupported"),
    }
}

/// herder edits files of its own machine, so the instance has to be on it too.
pub(super) fn same_host(endpoint: &Url) -> bool {
    endpoint.host_str().is_some_and(|host| {
        let ip = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>();
        host == "localhost" || ip.is_ok_and(|ip| ip.is_loopback())
    })
}

/// Reads and rewrites the configs; answers with the last rewritten file.
fn set_server(
    change: &ExtensionChange,
    targets: Vec<PathBuf>,
    files: &Files,
) -> Result<Option<PathBuf>, &'static str> {
    let seen = targets
        .into_iter()
        .map(|path| files.read(&path).map(|text| (path, text)))
        .collect::<io::Result<_>>()
        .map_err(|_| "config_unreadable")?;
    let mut last = None;
    for (path, previous, next) in server_rewrites(change, seen)? {
        match files.write(&path, previous.as_deref(), &next) {
            Ok(()) => last = Some(path),
            // The listing after it tells that a part of the change is missing.
            Err(_) if last.is_some() => break,
            Err(error) => return Err(unwritable(error)),
        }
    }
    Ok(last)
}

fn set_skill(
    change: &ExtensionChange,
    folder: &str,
    found: Option<&str>,
    files: &Files,
) -> Result<Option<PathBuf>, &'static str> {
    let path = skill_target(change, folder, found)?;
    let text = files.read(&path).map_err(|_| "skill_unreadable")?;
    match skill_step(change, found.is_some(), (path.clone(), text))? {
        SkillStep::Nothing => return Ok(None),
        SkillStep::Write((path, previous, next)) => files.write(&path, previous.as_deref(), &next),
        SkillStep::PutAway(folder) => files.put_away(&folder),
    }
    .map_err(unwritable)?;
    Ok(Some(path))
}

fn permission_path(folder: &str) -> PathBuf {
    config_files(folder)
        .into_iter()
        .rev()
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(folder).join("opencode.jsonc"))
}

/// An error means that nothing was changed.
pub async fn apply(
    peer: &OpenCodeConnection,
    change: &ExtensionChange,
) -> Result<ExtensionReceipt, &'static str> {
    if is_skill_switch(change) {
        return apply_skill_switch(peer, std::slice::from_ref(change))
            .await?
            .into_iter()
            .next()
            .ok_or("names_required")?;
    }
    let started = Instant::now();
    // Whoever calls the adapter, a name never leads out of the skills folder.
    plan_change(
        &ExtensionCaps::declared(&local_extensions("opencode")),
        change,
    )?;
    let unread = |error| match error {
        ExtensionReadError::ProjectNotFound => "project_not_found",
        ExtensionReadError::Unavailable => "source_unavailable",
    };
    if !same_host(peer.endpoint()) {
        return Err("harness_files_not_on_this_host");
    }
    let project = change.project.as_deref();
    let prepare = async {
        let writer = WRITER.lock().await;
        let config = extensions::get(peer, "/api/config", project)
            .await
            .map_err(unread)?;
        let rows = match change.kind {
            ExtensionKind::Mcp => Vec::new(),
            ExtensionKind::Skill => extensions::list(peer, &[change.kind], project)
                .await
                .map_err(unread)?,
        };
        Ok::<_, &'static str>((writer, config, rows))
    };
    // Late reads must not lead to a change whose answer nobody waits for.
    let (writer, config, rows) = timeout(PREPARE, prepare)
        .await
        .map_err(|_| "source_unavailable")??;
    let place = extensions::place(&Value::Null, &config, project);
    let folder = scope_folder(&place, change.scope()).ok_or("config_folder_unknown")?;
    let home = place.home.ok_or("config_folder_unknown")?;
    if !Path::new(home).is_dir() || project.is_some_and(|project| !Path::new(project).is_dir()) {
        return Err("harness_files_not_on_this_host");
    }
    let files = Files::new(home);
    let written = match change.kind {
        ExtensionKind::Mcp => {
            let declaring = declaring(&config, &place, &change.name, change.scope());
            let existing: Vec<PathBuf> = config_files(&folder)
                .into_iter()
                .filter(|path| path.is_file())
                .collect();
            set_server(
                change,
                server_targets(change.change, &declaring, &folder, &existing)?,
                &files,
            )?
        }
        ExtensionKind::Skill => {
            let found = row(change, &rows).and_then(|row| row.source.as_deref());
            set_skill(change, &folder, found, &files)?
        }
    };
    drop(writer);
    let written = written.map(|path| path.to_string_lossy().into_owned());
    let changed = written.is_some();
    if changed {
        sleep(NOTICE).await;
    }
    let mut last = None;
    // Everything ends by one moment, whatever OpenCode does with a single request.
    let _ = timeout_at(started + CONFIRM, async {
        while !last
            .as_ref()
            .is_some_and(|rows: &Vec<_>| verdict(change, rows).is_some())
        {
            if last.is_some() {
                sleep(NOTICE).await;
            }
            last = extensions::list(peer, &[change.kind], project).await.ok();
            if last.is_none() {
                sleep(NOTICE).await;
            }
        }
    })
    .await;
    Ok(receipt(change, changed, last.as_deref(), written))
}

fn is_skill_switch(change: &ExtensionChange) -> bool {
    change.kind == ExtensionKind::Skill
        && matches!(
            change.change,
            ExtensionAction::Enable | ExtensionAction::Disable | ExtensionAction::ProjectOnly
        )
}

/// Only one batch edit is persisted. Each rejected name leaves the draft unchanged.
fn plan_skill_switches(
    text: &str,
    changes: &[ExtensionChange],
    before: &[Extension],
) -> (String, Vec<Result<bool, &'static str>>) {
    let mut next = text.to_owned();
    let results = changes
        .iter()
        .map(|change| {
            if !before.iter().any(|row| row.name == change.name) {
                return Err("not_present");
            }
            let enabled = change.change == ExtensionAction::Enable;
            match super::extension_edit::edit_skill_permission(&next, &change.name, enabled)
                .map_err(refusal)?
            {
                Some(edited) => {
                    next = edited;
                    Ok(true)
                }
                None => Ok(false),
            }
        })
        .collect();
    (next, results)
}

pub async fn apply_many(
    peer: &OpenCodeConnection,
    changes: &[ExtensionChange],
) -> Result<Vec<Result<ExtensionReceipt, &'static str>>, &'static str> {
    let first = changes.first().ok_or("names_required")?;
    if is_skill_switch(first) {
        return apply_skill_switch(peer, changes).await;
    }
    let mut results = Vec::new();
    for change in changes {
        results.push(apply(peer, change).await);
    }
    Ok(results)
}

/// Native permissions determine whether a skill is available to the model.
pub async fn apply_skill_switch(
    peer: &OpenCodeConnection,
    changes: &[ExtensionChange],
) -> Result<Vec<Result<ExtensionReceipt, &'static str>>, &'static str> {
    let first = changes.first().ok_or("names_required")?;
    if changes.len() > 256 || !is_skill_switch(first) {
        return Err("invalid_skill_switch");
    }
    let caps = ExtensionCaps::declared(&local_extensions("opencode"));
    for change in changes {
        plan_change(&caps, change)?;
        if change.project != first.project
            || change.kind != first.kind
            || change.change != first.change
        {
            return Err("one_kind_scope_and_action_per_call");
        }
    }
    if !same_host(peer.endpoint()) {
        return Err("harness_files_not_on_this_host");
    }
    let _writer = WRITER.lock().await;
    if first.project.is_some() && first.change != ExtensionAction::ProjectOnly {
        return apply_native_skill_switch(peer, changes).await;
    }
    let config = extensions::get(peer, "/api/config", None)
        .await
        .map_err(|_| "source_unavailable")?;
    let settings =
        super::skill_scope::Settings::from_config(&config).ok_or("config_folder_unknown")?;
    let available = if first.change == ExtensionAction::ProjectOnly {
        Some(
            extensions::list(peer, &[ExtensionKind::Skill], None)
                .await
                .map_err(|_| "source_unavailable")?,
        )
    } else {
        None
    };
    let changes = changes.to_vec();
    let (native, scoped) = tokio::task::spawn_blocking(move || {
        let mut native = Vec::new();
        let scoped = changes
            .into_iter()
            .map(|change| {
                let managed = if let Some(available) = &available {
                    if available.iter().any(|row| row.name == change.name) {
                        Ok(true)
                    } else {
                        Err("not_present")
                    }
                } else {
                    settings.has_policy(&change.name)
                };
                match managed {
                    Ok(true) => Some(
                        settings
                            .switch(&change)
                            .and_then(|receipt| receipt.ok_or("invalid_switch_receipt")),
                    ),
                    Ok(false) => {
                        native.push(change);
                        None
                    }
                    Err(code) => Some(Err(code)),
                }
            })
            .collect();
        (native, scoped)
    })
    .await
    .map_err(|_| "config_confirmation_failed")?;
    let native = if native.is_empty() {
        Ok(vec![])
    } else {
        apply_native_skill_switch(peer, &native).await
    };
    Ok(finish_batch(scoped, native))
}

async fn apply_native_skill_switch(
    peer: &OpenCodeConnection,
    changes: &[ExtensionChange],
) -> Result<Vec<Result<ExtensionReceipt, &'static str>>, &'static str> {
    let first = changes.first().ok_or("names_required")?;
    let unread = |error| match error {
        ExtensionReadError::ProjectNotFound => "project_not_found",
        ExtensionReadError::Unavailable => "source_unavailable",
    };
    let project = first.project.as_deref();
    let config = extensions::get(peer, "/api/config", project)
        .await
        .map_err(unread)?;
    let before = extensions::list(peer, &[ExtensionKind::Skill], project)
        .await
        .map_err(unread)?;
    let place = extensions::place(&Value::Null, &config, project);
    let home = place.home.ok_or("config_folder_unknown")?;
    let folder = scope_folder(&place, first.scope()).ok_or("config_folder_unknown")?;
    let files = Files::new(home);
    let path = permission_path(&folder);
    let previous = files.read(&path).map_err(|_| "config_unreadable")?;
    let text = previous.as_deref().unwrap_or("{}\n");
    let (next, results) = plan_skill_switches(text, changes, &before);
    let confirmed = if next != text {
        files
            .write(&path, previous.as_deref(), &next)
            .map_err(unwritable)?;
        sleep(NOTICE).await;
        extensions::get(peer, "/api/config", project).await.ok()
    } else {
        Some(config)
    };
    Ok(changes
        .iter()
        .zip(results)
        .map(|(change, changed)| {
            let changed = changed?;
            let expected = change.change == ExtensionAction::Disable;
            let disabled = confirmed
                .as_ref()
                .map(|config| extensions::skill_disabled_from_config(config, &change.name));
            let effective = disabled == Some(expected);
            if !changed && disabled.is_some() && !effective {
                return Err("permission_rule_unoverridable");
            }
            Ok(ExtensionReceipt {
                changed,
                scope: change.scope(),
                outcome: match (effective, expected) {
                    (true, true) => ExtensionOutcome::Disabled,
                    (true, false) => ExtensionOutcome::Working,
                    _ => ExtensionOutcome::NotConfirmed,
                },
                status: disabled
                    .map(|disabled| if disabled { "disabled" } else { "loaded" }.to_owned()),
                error: (!effective).then(|| {
                    if disabled.is_some() {
                        "permission_rule_unoverridable"
                    } else {
                        "config_confirmation_failed"
                    }
                    .to_owned()
                }),
                source: None,
                login: None,
            })
        })
        .collect())
}

#[cfg(test)]
#[path = "extension_set_tests.rs"]
mod tests;
