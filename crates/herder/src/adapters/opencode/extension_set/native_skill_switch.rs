//! The existing native on/off switch for changes not owned by the scope journal.
use super::{config_files, refusal, scope_folder, unwritable, NOTICE};
use crate::{
    adapters::{
        ahap_contract::{Extension, ExtensionOutcome, ExtensionReceipt},
        opencode::{
            connection::OpenCodeConnection,
            extension_edit::edit_skill_permission,
            extension_files::Files,
            extensions::{self, ExtensionReadError},
        },
    },
    domain::extension_change::{ExtensionAction, ExtensionChange},
};
use serde_json::Value;
use std::path::PathBuf;
use tokio::time::sleep;

fn permission_path(folder: &str) -> PathBuf {
    config_files(folder)
        .into_iter()
        .rev()
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(folder).join("opencode.jsonc"))
}

/// Only one batch edit is persisted. Each rejected name leaves the draft unchanged.
pub(super) fn plan_skill_switches(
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
            match edit_skill_permission(&next, &change.name, enabled).map_err(refusal)? {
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

pub(super) async fn apply_native_skill_switch(
    peer: &OpenCodeConnection,
    changes: &[ExtensionChange],
) -> Result<Vec<Result<ExtensionReceipt, &'static str>>, &'static str> {
    let first = changes.first().ok_or("names_required")?;
    let unread = |error| match error {
        ExtensionReadError::ProjectNotFound => "project_not_found",
        ExtensionReadError::Unavailable => "source_unavailable",
    };
    let project = first.project.as_deref();
    let config = extensions::get_config(peer, project)
        .await
        .map_err(unread)?;
    let before = extensions::skill_inventory(peer, &config, project)
        .await
        .map_err(unread)?;
    let place = extensions::place(&Value::Null, &config.value, project);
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
        extensions::get_config(peer, project).await.ok()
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
                .map(|config| config.skill_disabled(&change.name));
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
