//! Durable skill intents. Native editors operate on one skill in the current text.
mod edits;
mod files;
mod tree;

use crate::{
    adapters::ahap_contract::{Extension, ExtensionOutcome, ExtensionReceipt},
    domain::extensions::{ExtensionKind, ExtensionScope},
    process::storage::hex,
};
use edits::{plan, Edit, Pending, Skill};
use files::{read, sync_folder, unwritable};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub use edits::{Editor, Entries, Patch};
pub use tree::Copy;
use tree::KeptCopy;

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rule {
    DenyName,
    DenyPaths { paths: Vec<PathBuf>, keep: PathBuf },
    Allow,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub project: Option<PathBuf>,
    pub rules: BTreeMap<PathBuf, Rule>,
    pub copy: Option<Copy>,
}

#[derive(Default, Serialize, Deserialize)]
struct Journal {
    active: BTreeMap<String, Skill>,
    pending: Option<Pending>,
}

pub struct Store {
    path: PathBuf,
    global: PathBuf,
}

impl Store {
    pub fn new(home: &Path, global_config: &Path) -> Self {
        Self::for_scope(home, global_config, global_config)
    }

    /// Keep a stable journal when the harness can select another config filename.
    pub fn for_scope(home: &Path, scope: &Path, global_config: &Path) -> Self {
        let id = hex(&Sha256::digest(scope.as_os_str().as_encoded_bytes()));
        Self {
            path: home
                .join(".local/state/agent-herder/skill-scope-v2")
                .join(id),
            global: global_config.to_owned(),
        }
    }

    fn read(&self) -> Result<Journal> {
        match read(&self.path.join("journal.json"))? {
            Some(text) => serde_json::from_str(&text).map_err(|_| "skill_scope_journal_unreadable"),
            None => Ok(Journal::default()),
        }
    }

    pub fn has_policy(&self, name: &str) -> Result<bool> {
        let journal = self.read()?;
        Ok(journal.pending.is_some() || journal.active.contains_key(name))
    }

    fn save(&self, journal: &Journal) -> Result<()> {
        let text = serde_json::to_string(journal).map_err(|_| "skill_scope_journal_unwritable")?;
        files::write(&self.path.join("journal.json"), &text, None, false)?;
        sync_folder(&self.path)
    }

    fn finish(&self, journal: &mut Journal, editor: Editor) -> Result<(bool, Option<KeptCopy>)> {
        let pending = journal.pending.take().expect("saved intent");
        if let Some(copy) = &pending.install {
            copy.install()?;
        }
        let mut changed = pending.install.is_some()
            || pending.retire.is_some()
            || journal.active.get(&pending.name) != pending.next.as_ref();
        for edit in &pending.edits {
            changed |= files::apply(edit, &pending.name, editor)?;
        }
        let warning = pending
            .retire
            .as_ref()
            .map(Copy::retire)
            .transpose()?
            .flatten();
        match pending.next {
            Some(skill) => {
                journal.active.insert(pending.name, skill);
            }
            None => {
                journal.active.remove(&pending.name);
            }
        }
        self.save(journal)?;
        Ok((changed, warning))
    }

    /// Adds state even when the harness omits a disabled skill from its native inventory.
    pub fn annotate(&self, rows: &mut Vec<Extension>) -> Result<()> {
        let journal = self.read()?;
        let names: BTreeSet<_> = journal
            .active
            .keys()
            .chain(journal.pending.iter().map(|pending| &pending.name))
            .collect();
        for name in names {
            let pending = journal
                .pending
                .as_ref()
                .filter(|pending| &pending.name == name);
            let policy = match pending {
                Some(pending) => pending.next.as_ref(),
                None => journal.active.get(name),
            };
            let found = rows
                .iter_mut()
                .find(|row| row.kind == ExtensionKind::Skill && row.name.as_str() == name.as_str());
            let row = match found {
                Some(row) => row,
                None => {
                    rows.push(Extension {
                        kind: ExtensionKind::Skill,
                        name: name.clone(),
                        scope: ExtensionScope::Global,
                        status: String::new(),
                        source: None,
                        description: None,
                        error: None,
                        transport: None,
                        target: None,
                        project: None,
                    });
                    rows.last_mut().expect("just inserted")
                }
            };
            let project = policy.and_then(|p| p.project.as_ref());
            row.status = match (policy, project) {
                (_, Some(_)) => "project",
                (Some(_), None) => "disabled",
                (None, None) => "loaded",
            }
            .into();
            row.project = project.map(|p| p.to_string_lossy().into_owned());
            if pending.is_some() {
                row.error = Some("skill_scope_pending".to_owned());
            }
        }
        Ok(())
    }

    /// Reconcile an interrupted intent before preparing a new one. Only the skill's
    /// previous native entries and replayable operations are journaled.
    pub fn switch(
        &self,
        name: &str,
        project: Option<&Path>,
        off: bool,
        build: impl FnOnce() -> Result<Policy>,
        editor: Editor,
    ) -> Result<ExtensionReceipt> {
        let _lock = files::lock(&self.path)?;
        let mut journal = self.read()?;
        let mut recovered = false;
        let mut warning = None;
        if let Some(pending) = &journal.pending {
            recovered = pending.name == name;
            match self.finish(&mut journal, editor) {
                Ok((_, note)) => warning = note,
                Err(code) => return Ok(pending_receipt(project, code)),
            }
        }

        let old = journal.active.get(name);
        if old.is_some_and(|old| old.project.as_deref() == project) && (off || project.is_some()) {
            return Ok(receipt(project, off, recovered, warning));
        }
        let policy = (off || project.is_some()).then(build).transpose()?;
        let paths = Edit::paths(&self.global, old, policy.as_ref());
        let current = paths
            .into_iter()
            .map(|path| read(&path).map(|text| (path, text)))
            .collect::<Result<_>>()?;
        let pending = plan(&self.global, name, old, policy, &current, editor)?;
        // An unmanaged `on` with no matching deny needs neither a write nor a journal.
        if old.is_none() && pending.next.is_none() && pending.edits.is_empty() {
            return Ok(receipt(project, off, recovered, warning));
        }
        journal.pending = Some(pending);
        self.save(&journal)?;
        match self.finish(&mut journal, editor) {
            Ok((changed, note)) => Ok(receipt(
                project,
                off,
                changed || recovered,
                note.or(warning),
            )),
            Err(code) => Ok(pending_receipt(project, code)),
        }
    }
}

pub(super) fn finish_batch(
    scoped: Vec<Option<Result<ExtensionReceipt>>>,
    native: Result<Vec<Result<ExtensionReceipt>>>,
) -> Vec<Result<ExtensionReceipt>> {
    let (mut native, error) = match native {
        Ok(receipts) => (receipts.into_iter(), "invalid_switch_receipt"),
        Err(code) => (Vec::new().into_iter(), code),
    };
    scoped
        .into_iter()
        .map(|scoped| scoped.unwrap_or_else(|| native.next().unwrap_or(Err(error))))
        .collect()
}

fn receipt(
    project: Option<&Path>,
    off: bool,
    changed: bool,
    warning: Option<KeptCopy>,
) -> ExtensionReceipt {
    ExtensionReceipt {
        outcome: if off {
            ExtensionOutcome::Disabled
        } else {
            ExtensionOutcome::Working
        },
        changed,
        scope: if project.is_some() {
            ExtensionScope::Project
        } else {
            ExtensionScope::Global
        },
        status: Some(
            if project.is_some() {
                "project"
            } else if off {
                "disabled"
            } else {
                "loaded"
            }
            .into(),
        ),
        error: warning
            .as_ref()
            .map(|_| "project_skill_edited_copy_kept".into()),
        source: warning.map(|kept| kept.path.to_string_lossy().into_owned()),
        login: None,
    }
}

fn pending_receipt(project: Option<&Path>, code: &str) -> ExtensionReceipt {
    let mut answer = receipt(project, false, false, None);
    answer.error = Some(code.into());
    answer.outcome = ExtensionOutcome::NotConfirmed;
    answer.status = Some("pending".into());
    answer
}

#[cfg(test)]
#[path = "skill_scope_tests.rs"]
mod tests;
