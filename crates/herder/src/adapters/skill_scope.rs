//! Durable, reversible file overlays. The caller supplies the native config renderer.
mod tree;

use crate::{
    adapters::ahap_contract::{Extension, ExtensionOutcome, ExtensionReceipt},
    domain::extensions::{ExtensionKind, ExtensionScope},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub use tree::Copy;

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

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Active {
    skills: BTreeMap<String, Policy>,
    configs: BTreeMap<PathBuf, Config>,
    #[serde(default)]
    restored: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Config {
    base: Option<String>,
    applied: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Edit {
    path: PathBuf,
    before: Option<String>,
    after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Pending {
    next: Active,
    edits: Vec<Edit>,
    install: Option<Copy>,
    retire: Option<Copy>,
}

#[derive(Default, Serialize, Deserialize)]
struct Journal {
    active: Active,
    pending: Option<Pending>,
}

type Render = fn(&str, &str, &Rule) -> Result<String>;

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(home: &Path, global_config: &Path) -> Self {
        let id = format!(
            "{:x}",
            Sha256::digest(global_config.as_os_str().as_encoded_bytes())
        );
        Self {
            path: home.join(".local/state/agent-herder/skill-scope").join(id),
        }
    }

    fn read(&self) -> Result<Journal> {
        match read(&self.path.join("journal.json"))? {
            Some(text) => serde_json::from_str(&text).map_err(|_| "skill_scope_journal_unreadable"),
            None => Ok(Journal::default()),
        }
    }

    fn lock(&self) -> Result<File> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.path)
            .map_err(unwritable)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.path.join("lock"))
            .map_err(unwritable)?;
        lock.lock().map_err(unwritable)?;
        Ok(lock)
    }

    fn save(&self, journal: &Journal) -> Result<()> {
        let text = serde_json::to_string(journal).map_err(|_| "skill_scope_journal_unwritable")?;
        write(&self.path.join("journal.json"), &text, None, false)?;
        sync_folder(&self.path)
    }

    /// Adds state even when the harness omits a disabled skill from its native inventory.
    pub fn annotate(&self, rows: &mut Vec<Extension>) -> Result<()> {
        let journal = self.read()?;
        let states = journal
            .pending
            .as_ref()
            .map_or(&journal.active.skills, |pending| &pending.next.skills);
        let names: BTreeSet<_> = journal.active.skills.keys().chain(states.keys()).collect();
        for name in names {
            let policy = states.get(name);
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
            if journal.pending.is_some() && journal.active.skills.get(name) != policy {
                row.error = Some("skill_scope_pending".to_owned());
            }
        }
        Ok(())
    }

    /// The callbacks only plan. Configs and the complete copy are preflighted before the
    /// intent is saved. An interrupted request is reconciled before accepting new intent.
    pub fn switch(
        &self,
        name: &str,
        project: Option<&Path>,
        off: bool,
        build: impl FnOnce(Option<&Policy>) -> Result<Policy>,
        render: Render,
    ) -> Result<Option<ExtensionReceipt>> {
        let _lock = self.lock()?;
        let mut journal = self.read()?;
        let mut recovered = false;
        let mut warning = None;
        if let Some(pending) = journal.pending.take() {
            match apply(&pending) {
                Ok(note) => {
                    recovered = journal.active.skills.get(name) != pending.next.skills.get(name);
                    warning = note;
                    journal.active = pending.next;
                    if let Err(code) = self.save(&journal) {
                        return Ok(Some(pending_receipt(project, code)));
                    }
                }
                Err(code) => return Ok(Some(pending_receipt(project, code))),
            }
        }

        let old = journal.active.skills.get(name);
        if !off && project.is_none() && old.is_none() {
            return Ok((recovered || journal.active.restored.contains(name))
                .then(|| receipt(None, false, recovered, warning)));
        }
        if old.is_some_and(|old| old.project.as_deref() == project) && (off || project.is_some()) {
            return Ok(Some(receipt(project, off, recovered, warning)));
        }

        let policy = if off || project.is_some() {
            Some(build(old)?)
        } else {
            None
        };
        let files = journal
            .active
            .configs
            .keys()
            .cloned()
            .chain(
                policy
                    .iter()
                    .flat_map(|policy| policy.rules.keys().cloned()),
            )
            .map(|path| read(&path).map(|text| (path, text)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let pending = plan(&journal.active, name, policy, &files, render)?;
        journal.pending = Some(pending);
        self.save(&journal)?;
        let pending = journal.pending.take().expect("saved intent");
        let note = match apply(&pending) {
            Ok(note) => note.or(warning),
            Err(code) => return Ok(Some(pending_receipt(project, code))),
        };
        journal.active = pending.next;
        if let Err(code) = self.save(&journal) {
            return Ok(Some(pending_receipt(project, code)));
        }
        Ok(Some(receipt(project, off, true, note)))
    }
}

fn plan(
    active: &Active,
    name: &str,
    wanted: Option<Policy>,
    files: &BTreeMap<PathBuf, Option<String>>,
    render: Render,
) -> Result<Pending> {
    let mut next = active.clone();
    let install = wanted.as_ref().and_then(|p| p.copy.clone());
    let retire = next.skills.get(name).and_then(|p| p.copy.clone());
    match wanted {
        Some(policy) => {
            next.restored.remove(name);
            next.skills.insert(name.to_owned(), policy);
        }
        None => {
            next.skills.remove(name);
            next.restored.insert(name.to_owned());
        }
    }
    next.configs.clear();
    let mut edits = Vec::new();
    for (path, current) in files {
        let base = if let Some(config) = active.configs.get(path) {
            if &config.applied != current {
                return Err("skill_scope_config_changed_meanwhile");
            }
            config.base.clone()
        } else {
            current.clone()
        };
        let mut applied = base.clone();
        let mut managed = false;
        for (skill, policy) in &next.skills {
            if let Some(rule) = policy.rules.get(path) {
                managed = true;
                let text = applied.as_deref().unwrap_or_default();
                let rendered = render(text, skill, rule)?;
                if rendered != text {
                    applied = Some(rendered);
                }
            }
        }
        if current != &applied {
            edits.push(Edit {
                path: path.clone(),
                before: current.clone(),
                after: applied.clone(),
            });
        }
        if managed {
            next.configs.insert(path.clone(), Config { base, applied });
        }
    }
    Ok(Pending {
        next,
        edits,
        install: install.clone().filter(|copy| Some(copy) != retire.as_ref()),
        retire: retire.filter(|copy| Some(copy) != install.as_ref()),
    })
}

fn apply(pending: &Pending) -> Result<Option<&'static str>> {
    if let Some(copy) = &pending.install {
        copy.install()?;
    }
    for edit in &pending.edits {
        apply_edit(edit)?;
    }
    pending
        .retire
        .as_ref()
        .map(Copy::retire)
        .transpose()
        .map(Option::flatten)
}

fn apply_edit(edit: &Edit) -> Result<()> {
    let current = read(&edit.path)?;
    if current == edit.after {
        return Ok(());
    }
    if current != edit.before {
        return Err("skill_scope_config_changed_meanwhile");
    }
    match &edit.after {
        Some(next) => write(&edit.path, next, edit.before.as_deref(), true)?,
        None => {
            fs::remove_file(&edit.path).map_err(unwritable)?;
        }
    }
    sync_folder(edit.path.parent().ok_or("skill_scope_invalid_path")?)
}

fn receipt(
    project: Option<&Path>,
    off: bool,
    changed: bool,
    warning: Option<&str>,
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
        error: warning.map(str::to_owned),
        source: None,
        login: None,
    }
}

fn pending_receipt(project: Option<&Path>, code: &str) -> ExtensionReceipt {
    let mut answer = receipt(project, false, false, Some(code));
    answer.outcome = ExtensionOutcome::NotConfirmed;
    answer.status = Some("pending".into());
    answer
}

fn read(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("skill_scope_config_unreadable"),
    }
}

fn write(path: &Path, text: &str, expected: Option<&str>, config: bool) -> Result<()> {
    // Rewrite a linked config's target, not its link.
    let path = if expected.is_some() {
        fs::canonicalize(path).map_err(unwritable)?
    } else {
        path.to_owned()
    };
    let folder = path.parent().ok_or("skill_scope_invalid_path")?;
    fs::create_dir_all(folder).map_err(unwritable)?;
    let mut tmp = tempfile::NamedTempFile::new_in(folder).map_err(unwritable)?;
    tmp.write_all(text.as_bytes()).map_err(unwritable)?;
    if expected.is_some() {
        let mode = fs::metadata(&path)
            .map_err(unwritable)?
            .permissions()
            .mode();
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))
            .map_err(unwritable)?;
    }
    tmp.as_file().sync_all().map_err(unwritable)?;
    if config && read(&path)?.as_deref() != expected {
        return Err("skill_scope_config_changed_meanwhile");
    }
    let keep = if config && expected.is_none() {
        tmp.persist_noclobber(path)
    } else {
        tmp.persist(path)
    };
    keep.map_err(|error| unwritable(error.error))?;
    Ok(())
}

fn sync_folder(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(unwritable)
}

fn unwritable(_: io::Error) -> &'static str {
    "skill_scope_files_not_writable"
}

#[cfg(test)]
#[path = "skill_scope_tests.rs"]
mod tests;
