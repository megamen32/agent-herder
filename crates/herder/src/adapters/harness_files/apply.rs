//! Reads and rewrites the files of a Codex or ZCode instance on this host.
//!
//! A file is replaced whole through a temporary file next to it, and only if nobody edited it
//! meanwhile (`opencode::extension_files::Files`), so a worker never reads half a config.
use super::{
    capabilities,
    plan::{self, Seen, Step},
    FileHarness,
};
use crate::{
    adapters::{
        ahap_contract::{Extension, ExtensionReceipt},
        opencode::extension_files::Files,
    },
    domain::{
        extension_change::{plan_change, ExtensionAction, ExtensionChange},
        extensions::{ExtensionCaps, ExtensionKind, ExtensionScope},
    },
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// One change of files at a time in this process; edits by others are caught on replace.
static WRITER: Mutex<()> = Mutex::new(());
const SKILL_LIMIT: u64 = 256 * 1024;

fn read(path: &Path) -> Result<Option<String>, &'static str> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("config_unreadable"),
    }
}

/// `SKILL.md` files of the folders, in their order; unreadable ones are left out.
fn skills(roots: &[PathBuf]) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path().join("SKILL.md"))
            .collect();
        paths.sort();
        for path in paths {
            let small =
                fs::metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() <= SKILL_LIMIT);
            if let Some(text) = small.then(|| fs::read_to_string(&path).ok()).flatten() {
                found.push((path, text));
            }
        }
    }
    found
}

fn seen(
    files: &FileHarness,
    project: Option<&str>,
    include_skills: bool,
) -> Result<Seen, &'static str> {
    let config = plan::config_path(files, project);
    Ok(Seen {
        text: read(&config)?,
        config,
        skills: if include_skills {
            skills(&plan::skill_roots(files, project))
        } else {
            vec![]
        },
    })
}

fn project_folder(project: Option<&str>) -> Result<(), &'static str> {
    match project {
        Some(project) if !Path::new(project).is_dir() => Err("project_not_found"),
        _ => Ok(()),
    }
}

/// The user's entries, and the project's when a project is named.
pub fn list(
    files: &FileHarness,
    kinds: &[ExtensionKind],
    project: Option<&str>,
) -> Result<Vec<Extension>, &'static str> {
    project_folder(project)?;
    let mut rows = plan::rows(
        files.harness,
        ExtensionScope::Global,
        &seen(files, None, kinds.contains(&ExtensionKind::Skill))?,
        kinds,
    )?;
    if let Some(project) = project {
        rows.extend(plan::rows(
            files.harness,
            ExtensionScope::Project,
            &seen(files, Some(project), kinds.contains(&ExtensionKind::Skill))?,
            kinds,
        )?);
    }
    if files.harness == super::Harness::Codex && kinds.contains(&ExtensionKind::Skill) {
        super::codex_scope::store(files).annotate(&mut rows)?;
    }
    Ok(rows)
}

fn unwritable(error: io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::ResourceBusy => "config_changed_meanwhile",
        _ => "files_not_writable",
    }
}

fn apply_one(
    files: &FileHarness,
    change: &ExtensionChange,
) -> Result<ExtensionReceipt, &'static str> {
    // Whoever calls, a name never leads out of the skills folder.
    plan_change(
        &ExtensionCaps::declared(&capabilities(files.harness)),
        change,
    )?;
    let project = change.project.as_deref();
    project_folder(project)?;
    let home = files
        .home
        .to_str()
        .filter(|_| files.home.is_dir())
        .ok_or("config_folder_unknown")?;
    let backups = Files::new(home);
    let _writer = WRITER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let step = match change.kind {
        ExtensionKind::Mcp => {
            let config = plan::config_path(files, project);
            plan::server_step(files.harness, &config, read(&config)?.as_deref(), change)?
        }
        ExtensionKind::Skill => {
            let roots = plan::skill_roots(files, project);
            let found = roots
                .iter()
                .map(|root| root.join(&change.name).join("SKILL.md"))
                .find(|path| path.is_file())
                .map(|path| read(&path).map(|text| (path, text.unwrap_or_default())))
                .transpose()
                .map_err(|_| "skill_unreadable")?;
            plan::skill_step(
                &roots,
                found
                    .as_ref()
                    .map(|(path, text)| (path.as_path(), text.as_str())),
                change,
            )?
        }
    };
    let written = match step {
        Step::Nothing => None,
        Step::Write {
            path,
            previous,
            next,
        } => {
            backups
                .write(&path, previous.as_deref(), &next)
                .map_err(unwritable)?;
            Some(path)
        }
        Step::PutAway(folder) => {
            backups.put_away(&folder).map_err(unwritable)?;
            Some(folder.join("SKILL.md"))
        }
    };
    let rows = match project {
        Some(project) => plan::rows(
            files.harness,
            ExtensionScope::Project,
            &seen(files, Some(project), change.kind == ExtensionKind::Skill)?,
            &[change.kind],
        ),
        None => plan::rows(
            files.harness,
            ExtensionScope::Global,
            &seen(files, None, change.kind == ExtensionKind::Skill)?,
            &[change.kind],
        ),
    }
    // The change is made; a listing that fails now only leaves it unconfirmed.
    .unwrap_or_default();
    let changed = written.is_some();
    Ok(plan::receipt(
        change,
        changed,
        &rows,
        written.map(|path| path.to_string_lossy().into_owned()),
    ))
}

/// Journal project policies independently; batch unmanaged Codex toggles into one atomic edit.
pub fn apply_many(
    files: &FileHarness,
    changes: &[ExtensionChange],
) -> Result<Vec<ExtensionReceipt>, &'static str> {
    let Some(first) = changes.first() else {
        return Err("names_required");
    };
    for change in changes {
        plan_change(
            &ExtensionCaps::declared(&capabilities(files.harness)),
            change,
        )?;
        if change.kind != first.kind || change.project != first.project {
            return Err("one_kind_and_scope_per_call");
        }
    }
    use ExtensionAction::{Disable, Enable, ProjectOnly};
    if files.harness != super::Harness::Codex || first.kind != ExtensionKind::Skill {
        return changes
            .iter()
            .map(|change| apply_one(files, change))
            .collect();
    }
    let store = super::codex_scope::store(files);
    let managed = changes
        .iter()
        .map(|change| match change.change {
            ProjectOnly => Ok(true),
            Enable | Disable if change.project.is_none() => store.has_policy(&change.name),
            _ => Ok(false),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if first.project.is_none()
        && matches!(first.change, Enable | Disable)
        && changes.iter().all(|change| change.change == first.change)
        && !managed.iter().any(|managed| *managed)
    {
        return switch_unmanaged_codex_skills(files, changes);
    }
    changes
        .iter()
        .zip(managed)
        .map(|(change, managed)| {
            if managed {
                return super::codex_scope::switch(files, change)?.ok_or("invalid_switch_receipt");
            }
            if matches!(change.change, Enable | Disable) {
                if change.project.is_none() {
                    return switch_unmanaged_codex_skills(files, std::slice::from_ref(change))?
                        .into_iter()
                        .next()
                        .ok_or("invalid_switch_receipt");
                }
                return switch_legacy_skill(files, change);
            }
            apply_one(files, change)
        })
        .collect()
}

// The native name rules preserve the original entries and don't need a project journal.
fn switch_unmanaged_codex_skills(
    files: &FileHarness,
    changes: &[ExtensionChange],
) -> Result<Vec<ExtensionReceipt>, &'static str> {
    let first = changes.first().ok_or("names_required")?;
    let home = files
        .home
        .to_str()
        .filter(|_| files.home.is_dir())
        .ok_or("config_folder_unknown")?;
    let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let config = plan::config_path(files, None);
    let previous = read(&config)?;
    let names: Vec<_> = changes.iter().map(|change| change.name.clone()).collect();
    let before = previous.as_deref().unwrap_or_default();
    let next = super::codex_toml::edit_skill_states(
        before,
        &names,
        first.change == ExtensionAction::Enable,
    )
    .map_err(|_| "config_unreadable")?;
    if let Some(next) = &next {
        Files::new(home)
            .write(&config, previous.as_deref(), next)
            .map_err(unwritable)?;
    }
    let seen = seen(files, None, true);
    let rows = seen
        .and_then(|seen| plan::rows(files.harness, first.scope(), &seen, &[first.kind]))
        .unwrap_or_default();
    let after = next.as_deref().unwrap_or(before);
    Ok(changes
        .iter()
        .map(|change| {
            let disabled = |text| {
                super::codex_toml::skill_disabled(text, &change.name).unwrap_or(false)
            };
            plan::receipt(
                change,
                disabled(before) != disabled(after),
                &rows,
                next.as_ref().map(|_| config.to_string_lossy().into_owned()),
            )
        })
        .collect())
}

// Explicit enable of a pre-existing deny, or an old project-scoped switch.
fn switch_legacy_skill(
    files: &FileHarness,
    change: &ExtensionChange,
) -> Result<ExtensionReceipt, &'static str> {
    let project = change.project.as_deref();
    project_folder(project)?;
    let home = files.home.to_str().ok_or("config_folder_unknown")?;
    let config = plan::config_path(files, project);
    let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let previous = read(&config)?;
    let enabled = change.change == ExtensionAction::Enable;
    let next = super::codex_toml::edit_skill_states(
        previous.as_deref().unwrap_or_default(),
        std::slice::from_ref(&change.name),
        enabled,
    )
    .map_err(|_| "config_unreadable")?;
    if let Some(next) = &next {
        Files::new(home)
            .write(&config, previous.as_deref(), next)
            .map_err(unwritable)?;
    }
    let mut receipt = plan::receipt(change, next.is_some(), &[], None);
    receipt.outcome = if enabled {
        crate::adapters::ahap_contract::ExtensionOutcome::Working
    } else {
        crate::adapters::ahap_contract::ExtensionOutcome::Disabled
    };
    receipt.status = Some(if enabled { "loaded" } else { "disabled" }.into());
    Ok(receipt)
}

/// An error means that nothing was changed.
pub fn apply(
    files: &FileHarness,
    change: &ExtensionChange,
) -> Result<ExtensionReceipt, &'static str> {
    apply_many(files, std::slice::from_ref(change))?
        .into_iter()
        .next()
        .ok_or("names_required")
}

#[cfg(test)]
#[path = "apply_tests.rs"]
mod tests;

/// One atomic edit of Codex's user config, with the native list supplying legacy paths.
pub(super) fn write_codex_skills(
    files: &FileHarness,
    names: &[String],
    paths: &[&str],
    enabled: bool,
) -> Result<bool, &'static str> {
    let _writer = WRITER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = plan::config_path(files, None);
    let previous = read(&path)?;
    let next = super::codex_toml::edit_skill_config(
        previous.as_deref().unwrap_or_default(),
        names,
        paths,
        enabled,
    )
    .map_err(|_| "config_unreadable")?;
    let Some(next) = next else {
        return Ok(false);
    };
    let home = files
        .home
        .to_str()
        .filter(|_| files.home.is_dir())
        .ok_or("config_folder_unknown")?;
    Files::new(home)
        .write(&path, previous.as_deref(), &next)
        .map_err(unwritable)?;
    Ok(true)
}
