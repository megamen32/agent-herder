//! Periodic filesystem edge for the loose-file policy.
//!
//! The default is list-only. An operator may opt into reversible archival with
//! `HERDER_ORPHAN_ARCHIVE=1`; even then only files named in `created_files`
//! evidence can move, and they move below `.herder-orphan-archive`.

use super::orphan_file_policy::{
    decide_orphan_file, extract_evidence, normalize_path, OrphanFileDecision, OrphanFileEvidence,
    OrphanFileObservation,
};
use super::WorkflowApplication;
use std::{
    collections::BTreeSet,
    env, fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const DAY_MS: u64 = 86_400_000;
const DEFAULT_INTERVAL_MS: u64 = 900_000;
const DEFAULT_MINIMUM_AGE_DAYS: u64 = 30;
const ARCHIVE_DIRECTORY: &str = ".herder-orphan-archive";

#[derive(Clone, Debug)]
pub struct OrphanSweepConfig {
    pub roots: Vec<PathBuf>,
    pub evidence_files: Vec<PathBuf>,
    pub minimum_age_days: u64,
    pub archive: bool,
}

#[derive(Debug, Default)]
pub struct OrphanSweepReport {
    pub decisions: Vec<OrphanFileDecision>,
    pub archived: Vec<PathBuf>,
    pub errors: Vec<String>,
}

impl OrphanSweepConfig {
    pub fn for_application(application: &WorkflowApplication) -> Self {
        let roots = env::var_os("HERDER_ORPHAN_ROOTS")
            .map(|value| env::split_paths(&value).collect())
            .filter(|roots: &Vec<PathBuf>| !roots.is_empty())
            .unwrap_or_else(|| vec![application.run_directory.clone()]);
        let database = application
            .session_db
            .as_deref()
            .unwrap_or(application.run_directory.as_path());
        let mut evidence_files = vec![WorkflowApplication::workflow_jobs_path(database)];
        if let Some(value) = env::var_os("HERDER_ORPHAN_EVIDENCE") {
            evidence_files.extend(env::split_paths(&value));
        }
        Self {
            roots,
            evidence_files,
            minimum_age_days: env::var("HERDER_ORPHAN_MIN_AGE_DAYS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(DEFAULT_MINIMUM_AGE_DAYS),
            archive: env::var("HERDER_ORPHAN_ARCHIVE").as_deref() == Ok("1"),
        }
    }
}

pub(super) struct OrphanFileSweep {
    next: u64,
    interval: u64,
    running: Option<tokio::task::JoinHandle<()>>,
}

impl Default for OrphanFileSweep {
    fn default() -> Self {
        let interval =
            if cfg!(debug_assertions) && env::var_os("HERDER_TEST_FAST_ORPHAN_SWEEP").is_some() {
                10_000
            } else {
                DEFAULT_INTERVAL_MS
            };
        Self {
            next: now_ms().saturating_add(interval),
            interval,
            running: None,
        }
    }
}

impl OrphanFileSweep {
    pub(super) fn tick(&mut self, application: &std::sync::Arc<WorkflowApplication>) {
        let now = now_ms();
        if now < self.next
            || self
                .running
                .as_ref()
                .is_some_and(|task| !task.is_finished())
        {
            return;
        }
        self.next = now.saturating_add(self.interval);
        let config = OrphanSweepConfig::for_application(application);
        let archive_enabled = config.archive;
        let task = tokio::spawn(async move {
            let report = tokio::task::spawn_blocking(move || sweep_once(&config, now))
                .await
                .unwrap_or_else(|error| OrphanSweepReport {
                    errors: vec![format!("orphan file sweep task failed: {error}")],
                    ..OrphanSweepReport::default()
                });
            report_log(&report, archive_enabled);
        });
        self.running = Some(task);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn is_script(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("sh" | "bash" | "zsh" | "fish" | "py" | "mjs" | "js" | "rb" | "pl" | "ps1")
    )
}

fn collect_files(root: &Path, output: &mut Vec<PathBuf>, errors: &mut Vec<String>, depth: usize) {
    if depth > 12 {
        errors.push(format!("scan depth exceeded: {}", root.display()));
        return;
    }
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            errors.push(format!("cannot scan {}: {error}", root.display()));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                errors.push(format!("cannot read {}: {error}", root.display()));
                continue;
            }
        };
        let path = entry.path();
        if path
            .file_name()
            .is_some_and(|name| name == ARCHIVE_DIRECTORY)
        {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                errors.push(format!("cannot stat {}: {error}", path.display()));
                continue;
            }
        };
        if file_type.is_dir() {
            collect_files(&path, output, errors, depth + 1);
        } else if file_type.is_file() {
            output.push(path);
        }
    }
}

fn read_evidence(
    config: &OrphanSweepConfig,
    files: &[PathBuf],
    errors: &mut Vec<String>,
) -> OrphanFileEvidence {
    let mut evidence = OrphanFileEvidence::default();
    let mut sources = BTreeSet::new();
    sources.extend(config.evidence_files.iter().cloned());
    sources.extend(files.iter().filter(|path| is_script(path)).cloned());
    for source in sources {
        let text = match fs::read_to_string(&source) {
            Ok(text) if text.len() <= 8 * 1024 * 1024 => text,
            Ok(_) => {
                errors.push(format!("evidence is too large: {}", source.display()));
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                errors.push(format!(
                    "cannot read evidence {}: {error}",
                    source.display()
                ));
                continue;
            }
        };
        let base = source.parent().unwrap_or_else(|| Path::new("."));
        evidence.merge(extract_evidence(&text, base));
    }
    evidence
}

fn file_age_days(path: &Path, now: u64) -> io::Result<u64> {
    let modified = fs::metadata(path)?.modified()?;
    let modified = modified
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX);
    Ok(now.saturating_sub(modified) / DAY_MS)
}

fn archive_path(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let relative = path.strip_prefix(root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "candidate is outside configured root",
        )
    })?;
    let destination = root.join(ARCHIVE_DIRECTORY).join(relative);
    if destination.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "archive destination already exists",
        ));
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(path, &destination)?;
    Ok(destination)
}

pub fn sweep_once(config: &OrphanSweepConfig, now: u64) -> OrphanSweepReport {
    let mut report = OrphanSweepReport::default();
    let mut files = Vec::new();
    for root in &config.roots {
        collect_files(root, &mut files, &mut report.errors, 0);
    }
    let evidence = read_evidence(config, &files, &mut report.errors);
    let mut seen = BTreeSet::new();
    for path in files {
        let path = normalize_path(&path, Path::new("."));
        if !seen.insert(path.clone()) {
            continue;
        }
        let age_days = match file_age_days(&path, now) {
            Ok(age_days) => age_days,
            Err(error) => {
                report
                    .errors
                    .push(format!("cannot age {}: {error}", path.display()));
                continue;
            }
        };
        let observation = OrphanFileObservation {
            path: path.clone(),
            age_days,
            named_in_session_or_script: evidence.referenced.contains(&path),
            in_use: false,
            provenance_known: evidence.created.contains(&path),
        };
        let decision = decide_orphan_file(&observation, config.minimum_age_days);
        if config.archive
            && let OrphanFileDecision::Archive { .. } = &decision
            && let Some(root) = config
                .roots
                .iter()
                .find(|root| path.starts_with(root.as_path()))
        {
            match archive_path(root, &path) {
                Ok(destination) => report.archived.push(destination),
                Err(error) => report
                    .errors
                    .push(format!("cannot archive {}: {error}", path.display())),
            }
        }
        report.decisions.push(decision);
    }
    report
}

fn report_log(report: &OrphanSweepReport, archive_enabled: bool) {
    if report.decisions.is_empty() && report.errors.is_empty() {
        return;
    }
    let listed = report
        .decisions
        .iter()
        .filter(|decision| matches!(decision, OrphanFileDecision::List { .. }))
        .count();
    let kept = report
        .decisions
        .iter()
        .filter(|decision| matches!(decision, OrphanFileDecision::Keep { .. }))
        .count();
    crate::application::log_queue::line(format!(
        "orphan_file_sweep: examined={} listed={} kept={} archived={} mode={} errors={}",
        report.decisions.len(),
        listed,
        kept,
        report.archived.len(),
        if archive_enabled {
            "reversible-archive"
        } else {
            "list-only"
        },
        report.errors.len()
    ));
    for decision in &report.decisions {
        let (kind, path, reason) = match decision {
            OrphanFileDecision::Archive { path, reason } => ("archive", path, reason),
            OrphanFileDecision::List { path, reason } => ("remind", path, reason),
            OrphanFileDecision::Keep { path, reason } => ("keep", path, reason),
        };
        crate::application::log_queue::line(format!(
            "orphan_file_sweep: {kind} {} ({reason})",
            path.display()
        ));
    }
    for error in &report.errors {
        crate::application::log_queue::line(format!("orphan_file_sweep: error {error}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::Path};
    use tempfile::tempdir;

    #[test]
    fn old_recorded_fixture_is_archived_but_foreign_file_is_only_reminded() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("runs");
        fs::create_dir_all(&root).unwrap();
        let left = root.join("left-behind.txt");
        let foreign = root.join("foreign.txt");
        fs::write(&left, "agent output").unwrap();
        fs::write(&foreign, "do not touch").unwrap();
        let record = directory.path().join("session.json");
        fs::write(&record, r#"{"created_files":["runs/left-behind.txt"]}"#).unwrap();

        let report = sweep_once(
            &OrphanSweepConfig {
                roots: vec![root.clone()],
                evidence_files: vec![record],
                minimum_age_days: 0,
                archive: true,
            },
            now_ms(),
        );

        let archive = root.join(ARCHIVE_DIRECTORY).join("left-behind.txt");
        assert_eq!(report.archived, vec![archive.clone()]);
        assert_eq!(fs::read_to_string(archive).unwrap(), "agent output");
        assert_eq!(fs::read_to_string(foreign).unwrap(), "do not touch");
        assert!(report.decisions.iter().any(|decision| matches!(
            decision,
            OrphanFileDecision::List { path, reason }
                if path.ends_with("foreign.txt")
                    && *reason == "origin unknown; review before any action"
        )));
    }
}
