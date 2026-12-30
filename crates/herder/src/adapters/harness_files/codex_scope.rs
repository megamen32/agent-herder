//! Path-specific skill denies leave a repository copy enabled.
use super::{plan, FileHarness};
use crate::{
    adapters::{
        ahap_contract::ExtensionReceipt,
        skill_scope::{Copy, Editor, Entries, Patch, Policy, Rule, Store},
    },
    domain::extension_change::{ExtensionAction, ExtensionChange},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table};

type Result<T> = std::result::Result<T, &'static str>;

pub(super) fn store(files: &FileHarness) -> Store {
    Store::new(&files.home, &plan::config_path(files, None))
}

pub(super) fn switch(
    files: &FileHarness,
    change: &ExtensionChange,
) -> Result<Option<ExtensionReceipt>> {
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
    store(files)
        .switch(
            &change.name,
            project.as_deref(),
            off,
            || {
                let global = plan::config_path(files, None);
                let (rule, copy) = if let Some(project) = &project {
                    let paths: Vec<_> = plan::skill_roots(files, None)
                        .iter()
                        .map(|root| root.join(&change.name).join("SKILL.md"))
                        .filter(|path| path.is_file())
                        .collect();
                    let source = paths
                        .first()
                        .and_then(|path| path.parent())
                        .ok_or("not_present")?;
                    let target = project.join(".agents/skills").join(&change.name);
                    if paths.iter().any(|path| {
                        path == &target.join("SKILL.md")
                            || (target.is_dir()
                                && fs::canonicalize(path).ok()
                                    == fs::canonicalize(target.join("SKILL.md")).ok())
                    }) {
                        return Err("project_skill_overlaps_global_source");
                    }
                    let copy = Copy::plan(source, &target)?;
                    (
                        Rule::DenyPaths {
                            paths,
                            keep: target.join("SKILL.md"),
                        },
                        copy,
                    )
                } else {
                    (Rule::DenyName, None)
                };
                Ok(Policy {
                    project: project.clone(),
                    rules: BTreeMap::from([(global, rule)]),
                    copy,
                })
            },
            Editor { capture, render },
        )
        .map(Some)
}

#[derive(Serialize, Deserialize)]
struct Entry {
    index: usize,
    table: String,
}

fn config(doc: &DocumentMut) -> Result<Option<&ArrayOfTables>> {
    let Some(skills) = doc.get("skills") else {
        return Ok(None);
    };
    let skills = skills.as_table().ok_or("config_unreadable")?;
    skills
        .get("config")
        .map(|item| item.as_array_of_tables().ok_or("config_unreadable"))
        .transpose()
}

fn config_mut(doc: &mut DocumentMut) -> Result<&mut ArrayOfTables> {
    let skills = doc
        .entry("skills")
        .or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_mut()
        .ok_or("config_unreadable")?;
    skills
        .entry("config")
        .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or("config_unreadable")
}

fn matches(item: &Table, name: &str, rule: &Rule) -> bool {
    if item.get("name").and_then(Item::as_str) == Some(name) {
        return true;
    }
    let Some(path) = item.get("path").and_then(Item::as_str).map(Path::new) else {
        return false;
    };
    match rule {
        Rule::DenyName => path == Path::new(name) || path.ends_with(name),
        Rule::DenyPaths { paths, keep } => {
            item.get("name").and_then(Item::as_str) == Some(name)
                || path == keep.as_path()
                || paths.iter().any(|global| global.as_path() == path)
        }
        Rule::Allow => false,
    }
}

fn capture(text: &str, name: &str, rule: &Rule) -> Result<Entries> {
    let doc = text
        .parse::<DocumentMut>()
        .map_err(|_| "config_unreadable")?;
    let mut saved = Vec::new();
    if let Some(config) = config(&doc)? {
        for (index, item) in config
            .iter()
            .enumerate()
            .filter(|(_, item)| matches(item, name, rule))
        {
            let mut doc = DocumentMut::new();
            config_mut(&mut doc)?.push(item.clone());
            saved.push(Entry {
                index,
                table: doc.to_string(),
            });
        }
    }
    serde_json::to_value(saved).map_err(|_| "skill_scope_journal_unwritable")
}

fn denied(key: &str, value: &str) -> Table {
    let mut entry = Table::new();
    entry.insert(key, toml_edit::value(value));
    entry.insert("enabled", toml_edit::value(false));
    entry
}

fn render(text: &str, name: &str, rule: &Rule, patch: Patch<'_>) -> Result<String> {
    let mut doc = text
        .parse::<DocumentMut>()
        .map_err(|_| "config_unreadable")?;
    let existing: Vec<_> = config(&doc)?
        .into_iter()
        .flat_map(ArrayOfTables::iter)
        .enumerate()
        .filter(|(_, item)| matches(item, name, rule))
        .map(|(index, _)| index)
        .collect();
    if let Patch::Enable = patch {
        let mut changed = false;
        if !existing.is_empty() {
            let rules = config_mut(&mut doc)?;
            for index in existing {
                let item = rules.get_mut(index).expect("entry exists");
                if let Some(value) = item.get_mut("enabled").and_then(Item::as_value_mut)
                    && let toml_edit::Value::Boolean(flag) = value
                    && !*flag.value()
                {
                    let decor = flag.decor().clone();
                    *value = true.into();
                    *value.decor_mut() = decor;
                    changed = true;
                }
            }
        }
        return Ok(if changed {
            doc.to_string()
        } else {
            text.to_owned()
        });
    }

    let new: Vec<_> = match patch {
        Patch::Apply => match rule {
            Rule::DenyName => vec![(usize::MAX, denied("name", name))],
            Rule::DenyPaths { paths, .. } => paths
                .iter()
                .map(|path| {
                    path.to_str()
                        .map(|path| (usize::MAX, denied("path", path)))
                        .ok_or("skill_scope_invalid_path")
                })
                .collect::<Result<_>>()?,
            Rule::Allow => return Err("action_unsupported"),
        },
        Patch::Restore(saved) => serde_json::from_value::<Vec<Entry>>(saved.clone())
            .map_err(|_| "skill_scope_journal_unreadable")?
            .into_iter()
            .map(|entry| {
                let doc = entry
                    .table
                    .parse::<DocumentMut>()
                    .map_err(|_| "skill_scope_journal_unreadable")?;
                let table = config(&doc)?
                    .and_then(|rules| rules.get(0))
                    .ok_or("skill_scope_journal_unreadable")?;
                Ok((entry.index, table.clone()))
            })
            .collect::<Result<_>>()?,
        Patch::Enable => unreachable!(),
    };

    if existing.is_empty() && new.is_empty() {
        return Ok(text.to_owned());
    }
    let rules = config_mut(&mut doc)?;
    if matches!(patch, Patch::Apply)
        && existing.len() == new.len()
        && existing.iter().zip(&new).all(|(index, (_, wanted))| {
            let item = rules.get(*index).expect("entry exists");
            item.len() == wanted.len()
                && wanted.iter().all(|(key, value)| {
                    item.get(key).is_some_and(|current| {
                        current.as_str() == value.as_str() && current.as_bool() == value.as_bool()
                    })
                })
        })
    {
        return Ok(text.to_owned());
    }
    for index in existing.into_iter().rev() {
        rules.remove(index);
    }
    for (index, mut item) in new {
        let index = index.min(rules.len());
        item.set_position(rules.get(index).and_then(Table::position));
        rules.insert(index, item);
    }
    if rules.is_empty() {
        let skills = doc
            .get_mut("skills")
            .and_then(Item::as_table_mut)
            .expect("skills table");
        skills.remove("config");
        if skills.is_empty() && skills.is_implicit() {
            doc.remove("skills");
        }
    }
    Ok(doc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::codex_toml;

    #[test]
    fn project_rule_replaces_name_and_only_manages_its_own_paths() {
        let text = "# keep\n[[skills.config]]\nname = 'note'\nenabled = false\n[[skills.config]]\npath = '/a/other/SKILL.md'\nenabled = false\n";
        let after = render(
            text,
            "note",
            &Rule::DenyPaths {
                paths: vec![PathBuf::from("/home/.agents/skills/note/SKILL.md")],
                keep: PathBuf::from("/project/.agents/skills/note/SKILL.md"),
            },
            Patch::Apply,
        )
        .unwrap();
        assert!(!after.contains("name = 'note'"));
        assert!(after.contains("/home/.agents/skills/note/SKILL.md"));
        assert!(after.contains("/a/other/SKILL.md"));
        assert!(!after.contains("/project/.agents/skills/note/SKILL.md"));
    }

    #[test]
    fn switches_survive_live_config_edits_and_a_manual_name_deny() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("project");
        let config = home.join("codex/config.toml");
        let skill = home.join(".agents/skills/note");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: note\ndescription: Probe\n---\n",
        )
        .unwrap();
        let baseline = "# leave this alone\n[[skills.config]]\nname = 'note'\nenabled = false\n";
        fs::write(&config, baseline).unwrap();
        let files = FileHarness::codex(config.parent().unwrap().to_owned(), home);
        let mut change = ExtensionChange {
            change: ExtensionAction::ProjectOnly,
            kind: crate::domain::extensions::ExtensionKind::Skill,
            name: "note".into(),
            project: Some(project.to_string_lossy().into_owned()),
            server: None,
            content: None,
            force: false,
        };
        assert!(switch(&files, &change).unwrap().unwrap().changed);
        assert!(project.join(".agents/skills/note/SKILL.md").is_file());
        assert!(!switch(&files, &change).unwrap().unwrap().changed);
        let external = "\n[projects.'/trusted elsewhere']\ntrust_level = 'trusted' # keep this\n";
        let live = fs::read_to_string(&config).unwrap();
        assert!(!live.contains("name = 'note'"));
        fs::write(&config, format!("{live}{external}")).unwrap();

        let mut other = change.clone();
        other.name = "other".into();
        other.change = ExtensionAction::Disable;
        other.project = None;
        assert!(switch(&files, &other).unwrap().unwrap().changed);

        // A's owned rule may already be gone when switching back on.
        let live = fs::read_to_string(&config).unwrap();
        let without_note = live.replace(
            &format!(
                "[[skills.config]]\npath = \"{}\"\nenabled = false\n",
                skill.join("SKILL.md").display()
            ),
            "",
        );
        assert_ne!(live, without_note);
        fs::write(&config, without_note).unwrap();

        change.change = ExtensionAction::Enable;
        change.project = None;
        assert!(switch(&files, &change).unwrap().unwrap().changed);
        assert!(!switch(&files, &change).unwrap().unwrap().changed);
        let live = fs::read_to_string(&config).unwrap();
        assert!(live.contains(external.trim_start()));
        assert!(live.contains("# leave this alone"));
        assert!(!codex_toml::skill_disabled(&live, "note").unwrap());
        assert!(codex_toml::skill_disabled(&live, "other").unwrap());
        assert!(!project.join(".agents/skills/note").exists());
        assert!(skill.join("SKILL.md").is_file());

        let manually_off = format!("{live}\n[[skills.config]]\nname = 'manual'\nenabled = false\n");
        fs::write(&config, manually_off).unwrap();
        change.name = "manual".into();
        assert!(switch(&files, &change).unwrap().unwrap().changed);
        assert!(!switch(&files, &change).unwrap().unwrap().changed);
        assert!(
            !codex_toml::skill_disabled(&fs::read_to_string(config).unwrap(), "manual").unwrap()
        );
    }
}
