//! Path-specific skill denies leave a repository copy enabled.
use super::{FileHarness, codex_toml, plan};
use crate::{
    adapters::{
        ahap_contract::ExtensionReceipt,
        skill_scope::{Copy, Policy, Rule, Store},
    },
    domain::extension_change::{ExtensionAction, ExtensionChange},
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
use toml_edit::{ArrayOfTables, Item, Table};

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
    store(files).switch(
        &change.name,
        project.as_deref(),
        off,
        |_| {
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
        render,
    )
}

fn render(text: &str, name: &str, rule: &Rule) -> Result<String> {
    match rule {
        Rule::DenyName => codex_toml::edit_skill_states(text, &[name.to_owned()], false)
            .map(|next| next.unwrap_or_else(|| text.to_owned()))
            .map_err(|_| "config_unreadable"),
        Rule::DenyPaths { paths, keep } => deny_paths(text, name, paths, keep),
        Rule::Allow => Err("action_unsupported"),
    }
}

fn deny_paths(text: &str, name: &str, paths: &[PathBuf], local: &Path) -> Result<String> {
    let mut document = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|_| "config_unreadable")?;
    let skills = document
        .entry("skills")
        .or_insert(Item::Table(Table::new()))
        .as_table_mut()
        .ok_or("config_unreadable")?;
    let rules = skills
        .entry("config")
        .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or("config_unreadable")?;
    for index in (0..rules.len()).rev() {
        let item = rules.get(index).expect("entry exists");
        let old_path = item.get("path").and_then(Item::as_str).map(Path::new);
        if item.get("name").and_then(Item::as_str) == Some(name)
            || old_path.is_some_and(|p| p == local || paths.iter().any(|path| path == p))
        {
            rules.remove(index);
        }
    }
    for path in paths {
        let mut entry = Table::new();
        entry.insert(
            "path",
            toml_edit::value(path.to_str().ok_or("skill_scope_invalid_path")?),
        );
        entry.insert("enabled", toml_edit::value(false));
        rules.push(entry);
    }
    Ok(document.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_rule_replaces_name_and_only_manages_its_own_paths() {
        let text = "# keep\n[[skills.config]]\nname = 'note'\nenabled = false\n[[skills.config]]\npath = '/a/other/SKILL.md'\nenabled = false\n";
        let after = deny_paths(
            text,
            "note",
            &[PathBuf::from("/home/.agents/skills/note/SKILL.md")],
            Path::new("/project/.agents/skills/note/SKILL.md"),
        )
        .unwrap();
        assert!(!after.contains("name = 'note'"));
        assert!(after.contains("/home/.agents/skills/note/SKILL.md"));
        assert!(after.contains("/a/other/SKILL.md"));
        assert!(!after.contains("/project/.agents/skills/note/SKILL.md"));
    }

    #[test]
    fn existing_name_deny_is_restored_even_if_on_is_repeated() {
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
        change.change = ExtensionAction::Enable;
        change.project = None;
        assert!(switch(&files, &change).unwrap().unwrap().changed);
        assert!(!switch(&files, &change).unwrap().unwrap().changed);
        assert_eq!(fs::read_to_string(config).unwrap(), baseline);
        assert!(!project.join(".agents/skills/note").exists());
        assert!(skill.join("SKILL.md").is_file());
    }
}
