//! Codex app-server projects the skill inventory, including plugin and system skills.
//! The app-server writes one name per RPC. Its user TOML setting can be edited atomically
//! for a whole batch instead; the app-server then confirms the effective state.
use super::{apply, clipped, FileHarness};
use crate::{
    adapters::{
        ahap_contract::{Extension, ExtensionOutcome, ExtensionReceipt},
        codex::read::CodexReader,
        skill_scope::finish_batch,
    },
    domain::{
        extension_change::{ExtensionAction, ExtensionChange},
        extensions::{ExtensionKind, ExtensionScope},
    },
};
use serde_json::Value;

fn rows(reply: &Value) -> Result<Vec<Extension>, &'static str> {
    let entries = reply["data"].as_array().ok_or("invalid_skill_inventory")?;
    if entries.iter().any(|entry| !entry["skills"].is_array()) {
        return Err("invalid_skill_inventory");
    }
    Ok(entries
        .iter()
        .flat_map(|entry| entry["skills"].as_array().into_iter().flatten())
        .filter_map(|skill| {
            Some(Extension {
                kind: ExtensionKind::Skill,
                name: skill["name"].as_str()?.to_owned(),
                scope: match skill["scope"].as_str()? {
                    "repo" => ExtensionScope::Project,
                    "system" | "admin" => ExtensionScope::Builtin,
                    _ => ExtensionScope::Global,
                },
                status: if skill["enabled"].as_bool()? {
                    "installed"
                } else {
                    "disabled"
                }
                .into(),
                project: None,
                source: skill["path"].as_str().map(str::to_owned),
                description: skill["description"].as_str().map(clipped),
                error: None,
                transport: None,
                target: None,
            })
        })
        .collect())
}

pub fn list(
    reader: &mut CodexReader,
    project: Option<&str>,
) -> Result<Vec<Extension>, &'static str> {
    rows(&reader.skills(project).map_err(|_| "source_unavailable")?)
}

pub fn inventory(
    reader: &mut CodexReader,
    files: &FileHarness,
    project: Option<&str>,
) -> Result<Vec<Extension>, &'static str> {
    let mut rows = list(reader, project)?;
    super::codex_scope::store(files).annotate(&mut rows)?;
    Ok(rows)
}

fn state(rows: &[Extension], name: &str) -> Option<bool> {
    let mut found = false;
    let mut enabled = false;
    let mut disabled = false;
    for row in rows.iter().filter(|row| row.name == name) {
        found = true;
        if row.status == "disabled" {
            disabled = true;
        } else {
            enabled = true;
        }
    }
    (found && !(enabled && disabled)).then_some(enabled)
}

fn receipt(
    change: &ExtensionChange,
    before: Option<bool>,
    after: Option<bool>,
    written: bool,
) -> ExtensionReceipt {
    let enabled = change.change == ExtensionAction::Enable;
    let confirmed = after == Some(enabled);
    ExtensionReceipt {
        changed: written && (before != after || after.is_none()),
        outcome: if !confirmed {
            ExtensionOutcome::NotConfirmed
        } else if enabled {
            ExtensionOutcome::Working
        } else {
            ExtensionOutcome::Disabled
        },
        scope: change.scope(),
        status: after.map(|enabled| if enabled { "installed" } else { "disabled" }.to_owned()),
        error: (!confirmed).then(|| "skill_state_not_effective".to_owned()),
        source: None,
        login: None,
    }
}

pub fn switch(
    reader: &mut CodexReader,
    files: &FileHarness,
    changes: &[ExtensionChange],
) -> Result<Vec<Result<ExtensionReceipt, &'static str>>, &'static str> {
    let first = changes.first().ok_or("names_required")?;
    if first.project.is_some() && first.change != ExtensionAction::ProjectOnly {
        return Ok(changes
            .iter()
            .map(|change| apply::apply(files, change))
            .collect());
    }
    let store = super::codex_scope::store(files);
    let mut native = Vec::new();
    let mut scoped = Vec::new();
    for change in changes {
        let managed = if change.change == ExtensionAction::ProjectOnly {
            Ok(true)
        } else {
            store.has_policy(&change.name)
        };
        scoped.push(match managed {
            Ok(true) => Some(
                super::codex_scope::switch(files, change)
                    .and_then(|receipt| receipt.ok_or("invalid_switch_receipt")),
            ),
            Ok(false) => {
                native.push(change);
                None
            }
            Err(code) => Some(Err(code)),
        });
    }
    // Preserve the completed journal receipts even if the native config cannot be read.
    let native = if native.is_empty() {
        Ok(vec![])
    } else {
        switch_native(reader, files, &native)
    };
    Ok(finish_batch(scoped, native))
}

fn switch_native(
    reader: &mut CodexReader,
    files: &FileHarness,
    changes: &[&ExtensionChange],
) -> Result<Vec<Result<ExtensionReceipt, &'static str>>, &'static str> {
    let first = changes.first().ok_or("names_required")?;
    let project = first.project.as_deref();
    let before = list(reader, project)?;
    let names: Vec<_> = changes
        .iter()
        .filter(|change| before.iter().any(|row| row.name == change.name))
        .map(|change| change.name.clone())
        .collect();
    let paths: Vec<_> = before
        .iter()
        .filter(|row| names.contains(&row.name))
        .filter_map(|row| row.source.as_deref())
        .collect();
    let enabled = first.change == ExtensionAction::Enable;
    let written = !names.is_empty() && apply::write_codex_skills(files, &names, &paths, enabled)?;
    let confirmed = if written {
        list(reader, project).ok()
    } else {
        Some(before.clone())
    };
    Ok(changes
        .iter()
        .map(|change| {
            if !names.contains(&change.name) {
                return Err("not_present");
            }
            let before = state(&before, &change.name);
            let after = confirmed
                .as_ref()
                .and_then(|rows| state(rows, &change.name));
            Ok(receipt(change, before, after, written))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_rows_keep_plugin_paths_and_builtin_scopes() {
        let reply = json!({"data":[{"skills":[
            {"name":"plug:one","path":"/plugins/cache/x/plug/1/skills/one/SKILL.md","scope":"user","enabled":false},
            {"name":"system","scope":"system","enabled":true},
            {"name":"plug:one","scope":"repo","enabled":true}
        ]}]});
        let rows = rows(&reply).unwrap();
        assert_eq!(rows[1].scope, ExtensionScope::Builtin);
        assert_eq!(rows[2].scope, ExtensionScope::Project);
        assert_eq!(state(&rows, "system"), Some(true));
        assert_eq!(state(&rows, "plug:one"), None);
        assert!(rows[0]
            .source
            .as_deref()
            .unwrap()
            .contains("/plug/1/skills/"));
        let change = ExtensionChange {
            change: ExtensionAction::Disable,
            kind: ExtensionKind::Skill,
            name: "system".into(),
            project: None,
            server: None,
            content: None,
            force: false,
        };
        assert_eq!(
            receipt(&change, Some(true), Some(false), true).outcome,
            ExtensionOutcome::Disabled
        );
        assert!(!receipt(&change, Some(false), Some(false), false).changed);
        assert_eq!(
            receipt(&change, Some(true), None, true).outcome,
            ExtensionOutcome::NotConfirmed
        );
    }
}
