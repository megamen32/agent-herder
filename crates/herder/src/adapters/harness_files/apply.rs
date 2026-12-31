//! Reads and rewrites the files of a Codex or ZCode instance on this host.
//!
//! A file is replaced whole through a temporary file next to it, and only if nobody edited it
//! meanwhile (`opencode::extension_files::Files`), so a worker never reads half a config.
use super::{
    FileHarness, capabilities,
    plan::{self, Seen, Step},
};
use crate::{
    adapters::{
        ahap_contract::{Extension, ExtensionReceipt},
        opencode::extension_files::Files,
    },
    domain::{
        extension_change::{ExtensionChange, plan_change},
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

/// Applies a skill switch with one config read and one atomic replacement.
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
    if files.harness != super::Harness::Codex
        || first.kind != ExtensionKind::Skill
        || !matches!(
            first.change,
            crate::domain::extension_change::ExtensionAction::Enable
                | crate::domain::extension_change::ExtensionAction::Disable
        )
    {
        return changes
            .iter()
            .map(|change| apply_one(files, change))
            .collect();
    }
    let project = first.project.as_deref();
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
    let config = plan::config_path(files, None);
    let previous = read(&config)?;
    let names: Vec<String> = changes.iter().map(|change| change.name.clone()).collect();
    let enabled = first.change == crate::domain::extension_change::ExtensionAction::Enable;
    let next = super::codex_toml::edit_skill_states(
        previous.as_deref().unwrap_or_default(),
        &names,
        enabled,
    )
    .map_err(|_| "config_unreadable")?;
    if let Some(next) = next.as_deref() {
        backups
            .write(&config, previous.as_deref(), next)
            .map_err(unwritable)?;
    }
    let seen = seen(files, None, true)?;
    let rows = plan::rows(files.harness, first.scope(), &seen, &[first.kind]).unwrap_or_default();
    Ok(changes
        .iter()
        .map(|change| {
            let before = super::codex_toml::skill_disabled(
                previous.as_deref().unwrap_or_default(),
                &change.name,
            )
            .unwrap_or(false);
            let after = super::codex_toml::skill_disabled(
                seen.text.as_deref().unwrap_or_default(),
                &change.name,
            )
            .unwrap_or(false);
            plan::receipt(
                change,
                before != after,
                &rows,
                next.as_ref().map(|_| config.to_string_lossy().into_owned()),
            )
        })
        .collect())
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
