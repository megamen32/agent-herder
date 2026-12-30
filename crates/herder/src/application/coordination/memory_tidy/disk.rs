//! Git and filesystem edge. All Git operations are local and scoped to the planned paths.
use super::{
    changed_records, due, record_name, secret_shaped, Counts, Files, Plan, Usage, INDEX, MAX_RECORD,
};
use crate::application::coordination::{memory_format::valid_name, memory_fs::Dir};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[cfg(test)]
#[path = "disk_tests.rs"]
mod tests;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

#[derive(Default, Serialize, Deserialize)]
pub struct State {
    pub scanned_through: u64,
    pub tidied_at: u64,
    pub baseline: BTreeMap<String, String>,
    #[serde(default)]
    pub seen: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    run: String,
    phase: Phase,
    projects: BTreeMap<String, ProjectPlan>,
    report: Report,
}

#[derive(Serialize, Deserialize)]
struct ProjectPlan {
    plan: Plan,
    state: State,
}

#[derive(PartialEq, Serialize, Deserialize)]
enum Phase {
    Before,
    Apply,
}

pub struct Snapshot {
    pub files: Files,
    pub fingerprint: String,
    pub can_tidy: bool,
    pub scanned_through: u64,
    pub seen: BTreeMap<String, u64>,
    pub usage: BTreeMap<String, Usage>,
}

#[derive(Deserialize)]
pub struct Proposal {
    pub project: String,
    pub fingerprint: String,
    pub evidence: Vec<super::Evidence>,
    pub changes: Vec<super::Change>,
    pub scan_through: u64,
    pub seen: BTreeMap<String, u64>,
    pub can_tidy: bool,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Report {
    pub projects: BTreeMap<String, Counts>,
    pub warnings: BTreeMap<String, String>,
    pub undo: Option<String>,
}

pub struct Repo {
    root: PathBuf,
    private: PathBuf,
}

fn io_error(error: &str) -> io::Error {
    io::Error::other(error)
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn hashes(files: &Files) -> BTreeMap<String, String> {
    files
        .iter()
        .filter(|(file, _)| record_name(file))
        .map(|(file, body)| (file.clone(), hex(body.as_bytes())))
        .collect()
}

fn fingerprint(files: &Files) -> io::Result<String> {
    Ok(hex(&serde_json::to_vec(files)?))
}

fn read_optional(dir: &Dir, name: &str) -> io::Result<Option<String>> {
    match dir.read(name) {
        Ok(file) => {
            let mut text = String::new();
            file.take(MAX_RECORD as u64 + 1).read_to_string(&mut text)?;
            if text.len() > MAX_RECORD {
                return Err(io_error(
                    "oversized memory file; leave the project unchanged",
                ));
            }
            Ok(Some(text))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match File::open(path) {
        Ok(file) => Ok(Some(serde_json::from_reader(file)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.sync_all()?;
    fs::rename(tmp, path)?;
    File::open(
        path.parent()
            .ok_or_else(|| io_error("invalid receipt directory"))?,
    )?
    .sync_all()
}

fn git(root: &Path, args: &[&str]) -> io::Result<Output> {
    Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(root)
        .args([
            "--literal-pathspecs",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args)
        .output()
}

fn checked(output: Output) -> io::Result<Vec<u8>> {
    if !output.status.success() {
        // Git errors may quote untrusted hooks, paths or private content.
        return Err(io_error(
            "local memory git operation failed; inspect receipt before retrying",
        ));
    }
    Ok(output.stdout)
}

impl Repo {
    pub fn open(root: PathBuf) -> io::Result<Self> {
        let git_dir = root.join(".git");
        if !fs::symlink_metadata(&git_dir)?.file_type().is_dir() {
            return Err(io_error("shared memory must be its own local git checkout"));
        }
        let private = git_dir.join("herder-memory-tidy");
        fs::create_dir_all(&private)?;
        Ok(Self { root, private })
    }

    pub fn projects(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str().filter(|n| valid_name(n)) {
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    fn project(&self, project: &str) -> io::Result<Dir> {
        if !valid_name(project) {
            return Err(io_error("invalid memory project"));
        }
        Dir::project(&self.root, project, false)
    }

    fn state_path(&self, project: &str) -> PathBuf {
        self.private.join(format!("{project}.state.json"))
    }

    fn usage_path(&self, project: &str) -> PathBuf {
        self.private.join(format!("{project}.usage.json"))
    }

    pub fn record_use(&self, project: &str, files: &[String], at: u64) -> io::Result<()> {
        let _dir = self.project(project)?;
        let _lock = self.lock()?;
        let path = self.usage_path(project);
        let mut usage = read_json(&path)?.unwrap_or_default();
        super::note_usage(&mut usage, files, at);
        write_json(&path, &usage)
    }

    fn pending_path(&self) -> PathBuf {
        self.private.join("pending.json")
    }

    fn receipt_path(&self, run: &str) -> PathBuf {
        self.private
            .join(format!("{}.receipt.json", hex(run.as_bytes())))
    }

    fn lock(&self) -> io::Result<File> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.private.join("lock"))?;
        file.lock()?;
        Ok(file)
    }

    fn files(&self, project: &str, dir: &Dir) -> io::Result<Files> {
        let mut files = Files::new();
        for entry in fs::read_dir(self.root.join(project))? {
            let entry = entry?;
            let Some(name) = entry.file_name().into_string().ok() else {
                continue;
            };
            if (name == INDEX || record_name(&name))
                && let Some(text) = read_optional(dir, &name)?
            {
                files.insert(name, text);
            }
        }
        Ok(files)
    }

    // Before the first tidy, measure against the latest commit already 24 h old.
    // If the folder hasn't existed that long, it is not due.
    fn initial_due(&self, project: &str, now: u64, files: &Files) -> io::Result<bool> {
        let before = format!("--before=@{}", now.saturating_sub(super::DAY) / 1000);
        let id = String::from_utf8_lossy(&checked(git(
            &self.root,
            &["rev-list", "-1", &before, "HEAD"],
        )?)?)
        .trim()
        .to_owned();
        if id.is_empty() {
            return Ok(false);
        }
        let listing = checked(git(
            &self.root,
            &["ls-tree", "-z", "--name-only", &format!("{id}:{project}")],
        )?);
        let listing = match listing {
            Ok(bytes) => bytes,
            Err(error) => {
                // A project absent from an otherwise valid old tree had zero records.
                let dirs = checked(git(&self.root, &["ls-tree", "-z", "--name-only", &id])?)?;
                if dirs.split(|b| *b == 0).any(|p| p == project.as_bytes()) {
                    return Err(error);
                }
                return Ok(due(
                    now,
                    now.saturating_sub(super::DAY),
                    hashes(files).len(),
                ));
            }
        };
        let mut baseline = BTreeMap::new();
        for file in listing
            .split(|b| *b == 0)
            .filter_map(|p| std::str::from_utf8(p).ok())
            .filter(|p| record_name(p))
        {
            let text = checked(git(
                &self.root,
                &["show", &format!("{id}:{project}/{file}")],
            )?)?;
            baseline.insert(file.to_owned(), hex(&text));
        }
        Ok(due(
            now,
            now.saturating_sub(super::DAY),
            changed_records(&baseline, &hashes(files)),
        ))
    }

    pub fn recover_pending(&self) -> io::Result<()> {
        let _lock = self.lock()?;
        self.recover()
    }

    pub fn snapshot(&self, project: &str, now: u64) -> io::Result<Snapshot> {
        let dir = self.project(project)?;
        let _project_lock = dir.lock()?;
        let state: State = read_json(&self.state_path(project))?.unwrap_or_default();
        let files = self.files(project, &dir)?;
        let can_tidy = if state.tidied_at == 0 {
            self.initial_due(project, now, &files)?
        } else {
            due(
                now,
                state.tidied_at,
                changed_records(&state.baseline, &hashes(&files)),
            )
        };
        Ok(Snapshot {
            fingerprint: fingerprint(&files)?,
            files,
            can_tidy,
            scanned_through: state.scanned_through,
            seen: state.seen,
            usage: read_json(&self.usage_path(project))?.unwrap_or_default(),
        })
    }

    fn project_plan(
        &self,
        proposal: &Proposal,
        dir: &Dir,
        now: u64,
        date: &str,
    ) -> io::Result<ProjectPlan> {
        let project = &proposal.project;
        let files = self.files(project, dir)?;
        let previous: State = read_json(&self.state_path(project))?.unwrap_or_default();
        if fingerprint(&files)? != proposal.fingerprint
            || previous.scanned_through > now
            || previous.tidied_at > now
        {
            return Err(io_error(
                "memory changed during review; review a fresh snapshot next run",
            ));
        }
        let can_tidy = proposal.can_tidy
            && if previous.tidied_at == 0 {
                self.initial_due(project, now, &files)?
            } else {
                due(
                    now,
                    previous.tidied_at,
                    changed_records(&previous.baseline, &hashes(&files)),
                )
            };
        let plan = super::validate(
            &files,
            &proposal.evidence,
            &proposal.changes,
            can_tidy,
            date,
        )
        .map_err(io_error)?;
        if plan
            .edits
            .values()
            .filter_map(|e| e.before.as_deref())
            .any(secret_shaped)
        {
            return Err(io_error("key-shaped text in git pre-image"));
        }
        let mut state = State {
            scanned_through: previous.scanned_through.max(proposal.scan_through.min(now)),
            ..previous
        };
        state
            .seen
            .extend(proposal.seen.iter().map(|(key, at)| (key.clone(), *at)));
        let through = state.scanned_through;
        state
            .seen
            .retain(|_, seen| *seen > through || *seen >= now.saturating_sub(7 * super::DAY));
        if can_tidy {
            let mut after = files;
            for (file, edit) in &plan.edits {
                if let Some(text) = &edit.after {
                    after.insert(file.clone(), text.clone());
                } else {
                    after.remove(file);
                }
            }
            state.tidied_at = now;
            state.baseline = hashes(&after);
        }
        Ok(ProjectPlan { plan, state })
    }

    pub fn apply(
        &self,
        run: &str,
        proposals: Vec<Proposal>,
        now: u64,
        mut report: Report,
    ) -> io::Result<Report> {
        let _lock = self.lock()?;
        self.recover()?;
        let receipt = self.receipt_path(run);
        if let Some(report) = read_json(&receipt)? {
            return Ok(report);
        }
        let date = chrono::DateTime::from_timestamp_millis(
            i64::try_from(now).map_err(|_| io_error("invalid run time"))?,
        )
        .ok_or_else(|| io_error("invalid run time"))?
        .date_naive()
        .to_string();
        let mut projects = BTreeMap::new();
        let mut locked = BTreeMap::new();
        for proposal in proposals {
            let name = &proposal.project;
            if locked.contains_key(name) {
                return Err(io_error("duplicate project in batch"));
            }
            let dir = self.project(name)?;
            let project_lock = dir.lock()?;
            match self.project_plan(&proposal, &dir, now, &date) {
                Ok(plan) => {
                    report
                        .projects
                        .insert(name.clone(), plan.plan.counts.clone());
                    projects.insert(name.clone(), plan);
                    locked.insert(name.clone(), (dir, project_lock));
                }
                Err(error) => {
                    report.warnings.insert(name.clone(), error.to_string());
                }
            }
        }
        let names = projects
            .iter()
            .flat_map(|(project, batch)| {
                batch
                    .plan
                    .edits
                    .keys()
                    .map(move |file| format!("{project}/{file}"))
            })
            .collect::<Vec<_>>();
        let mut args = vec!["diff", "--cached", "--quiet", "--"];
        args.extend(names.iter().map(String::as_str));
        if !names.is_empty() && !git(&self.root, &args)?.status.success() {
            return Err(io_error(
                "a proposed memory path already has staged changes",
            ));
        }
        let pending = Pending {
            run: run.to_owned(),
            phase: Phase::Before,
            projects,
            report,
        };
        write_json(&self.pending_path(), &pending)?;
        self.finish(pending, &locked)
    }

    fn recover(&self) -> io::Result<()> {
        let Some(pending): Option<Pending> = read_json(&self.pending_path())? else {
            return Ok(());
        };
        let mut locked = BTreeMap::new();
        for project in pending.projects.keys() {
            let dir = self.project(project)?;
            let guard = dir.lock()?;
            locked.insert(project.clone(), (dir, guard));
        }
        self.finish(pending, &locked).map(|_| ())
    }

    fn finish(
        &self,
        mut pending: Pending,
        dirs: &BTreeMap<String, (Dir, File)>,
    ) -> io::Result<Report> {
        let key = hex(pending.run.as_bytes());
        if pending.phase == Phase::Apply
            && let Some(commit) = self.apply_commit(&key)?
        {
            // Git can prove the send happened even if there were hand edits
            // after publication but before the report reached the workflow.
            pending.report.undo = Some(commit);
            return self.finish_receipt(pending);
        }
        let path = self.pending_path();
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut added = Vec::new();
        for (project, batch) in &pending.projects {
            let dir = &dirs[project].0;
            for (file, edit) in &batch.plan.edits {
                let have = read_optional(dir, file)?;
                if have != edit.before && (pending.phase == Phase::Before || have != edit.after) {
                    return Err(io_error("pending memory transaction conflicts with another writer; inspect its journal"));
                }
                let name = format!("{project}/{file}");
                after.push(name.clone());
                if edit.before.is_some() {
                    before.push(name);
                } else {
                    added.push(name);
                }
            }
        }
        if pending.phase == Phase::Before {
            self.commit(
                &before,
                &format!("memory-tidy-daily: checkpoint {key}"),
                true,
            )?;
            pending.phase = Phase::Apply;
            write_json(&path, &pending)?;
        }
        for (project, batch) in &pending.projects {
            let dir = &dirs[project].0;
            // Publish the index after its record files.
            for (file, edit) in batch
                .plan
                .edits
                .iter()
                .filter(|(file, _)| *file != INDEX)
                .chain(batch.plan.edits.get_key_value(INDEX))
            {
                let have = read_optional(dir, file)?;
                if have == edit.after {
                    continue;
                }
                if have != edit.before {
                    return Err(io_error(
                        "memory changed during publication; inspect its journal",
                    ));
                }
                match &edit.after {
                    Some(text) => dir.stage(text.as_bytes())?.publish(file)?,
                    None => dir.remove(file)?,
                }
            }
        }
        self.intent(&added)?;
        if !after.is_empty() {
            self.commit(&after, &format!("memory-tidy-daily: apply {key}"), false)?;
            pending.report.undo = Some(
                self.apply_commit(&key)?
                    .ok_or_else(|| io_error("memory apply commit not found"))?,
            );
        }
        self.finish_receipt(pending)
    }

    fn apply_commit(&self, key: &str) -> io::Result<Option<String>> {
        let head = checked(git(
            &self.root,
            &[
                "log",
                "-1",
                "--format=%H",
                "--fixed-strings",
                &format!("--grep=memory-tidy-daily: apply {key}"),
            ],
        )?)?;
        let head = String::from_utf8_lossy(&head);
        let id = head.trim();
        Ok((!id.is_empty()).then(|| id.to_owned()))
    }

    fn finish_receipt(&self, pending: Pending) -> io::Result<Report> {
        for (project, batch) in &pending.projects {
            write_json(&self.state_path(project), &batch.state)?;
        }
        write_json(&self.receipt_path(&pending.run), &pending.report)?;
        fs::remove_file(self.pending_path())?;
        Ok(pending.report)
    }

    fn intent(&self, names: &[String]) -> io::Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        let mut args = vec!["add", "-N", "--"];
        args.extend(names.iter().map(String::as_str));
        checked(git(&self.root, &args)?)?;
        Ok(())
    }

    fn commit(&self, names: &[String], message: &str, checkpoint: bool) -> io::Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        if checkpoint {
            self.intent(names)?;
        }
        let mut args = vec!["diff", "--no-ext-diff", "--quiet", "HEAD", "--"];
        args.extend(names.iter().map(String::as_str));
        match git(&self.root, &args)?.status.code() {
            Some(0) => Ok(()), // Checkpoint already in Git, or recovered final commit.
            Some(1) => {
                let mut args = vec!["commit", "--only", "-m", message, "--"];
                args.extend(names.iter().map(String::as_str));
                checked(git(&self.root, &args)?)?;
                Ok(())
            }
            _ => Err(io_error("cannot compare memory paths with git HEAD")),
        }
    }
}
