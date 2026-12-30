//! Pure entry-level planning. A pending edit says what to do, never what the
//! containing config used to look like.
use super::{Copy, Policy, Result, Rule};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

/// Opaque, harness-native snapshots of this skill's own entries (and their positions).
pub type Entries = serde_json::Value;

#[derive(Clone, Copy)]
pub enum Patch<'a> {
    Apply,
    Restore(&'a Entries),
    Enable,
}

#[derive(Clone, Copy)]
pub struct Editor {
    pub capture: fn(&str, &str, &Rule) -> Result<Entries>,
    pub render: fn(&str, &str, &Rule, Patch<'_>) -> Result<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Slot {
    rule: Rule,
    former: Entries,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Skill {
    pub project: Option<PathBuf>,
    slots: BTreeMap<PathBuf, Slot>,
    copy: Option<Copy>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Edit {
    pub path: PathBuf,
    undo: Option<Slot>,
    apply: Option<Rule>,
    enable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Pending {
    pub name: String,
    pub next: Option<Skill>,
    pub edits: Vec<Edit>,
    pub install: Option<Copy>,
    pub retire: Option<Copy>,
}

impl Edit {
    pub fn paths(global: &Path, old: Option<&Skill>, wanted: Option<&Policy>) -> BTreeSet<PathBuf> {
        old.into_iter()
            .flat_map(|skill| skill.slots.keys().cloned())
            .chain(
                wanted
                    .into_iter()
                    .flat_map(|policy| policy.rules.keys().cloned()),
            )
            .chain(wanted.is_none().then(|| global.to_owned()))
            .collect()
    }

    pub fn render(&self, text: &str, name: &str, editor: Editor) -> Result<String> {
        let render = editor.render;
        let restored = match &self.undo {
            Some(slot) => render(text, name, &slot.rule, Patch::Restore(&slot.former))?,
            None => text.to_owned(),
        };
        match &self.apply {
            Some(rule) => render(&restored, name, rule, Patch::Apply),
            None if self.enable && self.undo.is_none() => {
                let rule = self
                    .undo
                    .as_ref()
                    .map_or(&Rule::DenyName, |slot| &slot.rule);
                render(&restored, name, rule, Patch::Enable)
            }
            None => Ok(restored),
        }
    }
}

pub(super) fn plan(
    global: &Path,
    name: &str,
    old: Option<&Skill>,
    wanted: Option<Policy>,
    files: &BTreeMap<PathBuf, Option<String>>,
    editor: Editor,
) -> Result<Pending> {
    let install = wanted.as_ref().and_then(|policy| policy.copy.clone());
    let retire = old.and_then(|skill| skill.copy.clone());
    let mut next = wanted.as_ref().map(|policy| Skill {
        project: policy.project.clone(),
        slots: BTreeMap::new(),
        copy: install.clone(),
    });
    let mut edits = Vec::new();
    for path in Edit::paths(global, old, wanted.as_ref()) {
        let current = files
            .get(&path)
            .ok_or("skill_scope_config_unreadable")?
            .as_deref()
            .unwrap_or_default();
        let old_slot = old.and_then(|skill| skill.slots.get(&path));
        let rule = wanted.as_ref().and_then(|policy| policy.rules.get(&path));
        let (undo, slot) = match (old_slot, rule) {
            (Some(slot), Some(rule)) if &slot.rule == rule => (None, Some(slot.clone())),
            (old, rule) => {
                let slot = if let Some(rule) = rule {
                    let restored = if let Some(old) = old {
                        (editor.render)(current, name, &old.rule, Patch::Restore(&old.former))?
                    } else {
                        current.to_owned()
                    };
                    Some(Slot {
                        rule: rule.clone(),
                        former: (editor.capture)(&restored, name, rule)?,
                    })
                } else {
                    None
                };
                (old.cloned(), slot)
            }
        };
        let edit = Edit {
            enable: wanted.is_none() && path.as_path() == global,
            path: path.clone(),
            undo,
            apply: rule.cloned(),
        };
        let rendered = edit.render(current, name, editor)?;
        if let (Some(next), Some(slot)) = (&mut next, slot) {
            next.slots.insert(path, slot);
        }
        // Keep even no-op edits for managed transitions: after a crash they run
        // against the then-current file, not just against the preflight contents.
        if old.is_some() || wanted.is_some() || rendered != current {
            edits.push(edit);
        }
    }
    Ok(Pending {
        name: name.to_owned(),
        next,
        edits,
        install: install.clone().filter(|copy| Some(copy) != retire.as_ref()),
        retire: retire.filter(|copy| Some(copy) != install.as_ref()),
    })
}
