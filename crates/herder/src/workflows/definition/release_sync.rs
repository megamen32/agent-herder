//! Saved copies of the workflow files follow the release that starts herder.
//!
//! A saved copy is replaced with the text compiled into this binary only when it still equals a text
//! herder itself shipped: a Git version of the same file (`workflows/history.sha256`) or a text an
//! earlier start of herder recorded next to the store. A copy somebody changed by hand stays and is
//! named in one `attention:` line. Triggers, automations, state and budgets stay; only the source
//! changes, through the ordinary save with the copy's current revision. Nothing here stops the start.
//! The disabled-by-default skill review is also saved for new owners.

use super::super::*;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

type Trigger = crate::mcp::catalog::WorkflowTrigger;
type Save<'a> = dyn Fn(&str, &str, u64, Option<Vec<Trigger>>) -> io::Result<WorkflowDefinition> + 'a;

/// Release workflows compiled into this binary, including recipes embedded in Rust.
const RELEASE_WORKFLOWS: &[(&str, &str)] = &[
    ("account-move", include_str!("../../../workflows/account-move.ts")),
    ("bezbrowser-chat", include_str!("../../../workflows/bezbrowser-chat.ts")),
    ("ci-repair", include_str!("../../../workflows/ci-repair.ts")),
    ("daily-check", include_str!("../../../workflows/daily-check.ts")),
    ("focus-group", include_str!("../../../workflows/focus-group.ts")),
    ("hand-out", include_str!("../../../workflows/hand-out.ts")),
    ("lead-branch-debt", include_str!("../../../workflows/lead-branch-debt.ts")),
    ("lead-sessions-stalled", include_str!("../../../workflows/lead-sessions-stalled.ts")),
    ("limit-handover", include_str!("../../../workflows/limit-handover.ts")),
    #[cfg(unix)]
    (super::super::memory_tidy::NAME, super::super::memory_tidy::SOURCE),
    ("merge-green", include_str!("../../../workflows/merge-green.ts")),
    ("nightly-live-path", include_str!("../../../workflows/nightly-live-path.ts")),
    ("np-repair", include_str!("../../../workflows/np-repair.ts")),
    ("skill-review", include_str!("../../../workflows/skill-review.ts")),
    ("unfinished-review", include_str!("../../../workflows/unfinished-review.ts")),
    ("worktree-sweep", include_str!("../../../workflows/worktree-sweep.ts")),
];

const HISTORY: &str = include_str!("../../../workflows/history.sha256");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::workflows) enum ReleaseDecision {
    /// The saved copy already is the release text.
    Current,
    /// The saved copy is a text herder shipped before: replace it.
    Update,
    /// Somebody changed the saved copy: leave it and name it.
    HandEdited,
}

pub(in crate::workflows) fn release_source_hash(source: &str) -> String {
    Sha256::digest(source.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Pure decision for one saved copy; `known` holds the hashes of texts herder shipped.
pub(in crate::workflows) fn release_decision(saved: &str, known: &BTreeSet<String>, next: &str) -> ReleaseDecision {
    if saved == next {
        ReleaseDecision::Current
    } else if known.contains(&release_source_hash(saved)) {
        ReleaseDecision::Update
    } else {
        ReleaseDecision::HandEdited
    }
}

fn compiled_history() -> BTreeSet<String> {
    HISTORY.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

/// Triggers to pass so the saved schedule stays: none when the new text derives the same ones.
fn kept_triggers(current: &WorkflowDefinition, next: &str) -> Option<Vec<Trigger>> {
    (workflow_triggers_from_source(next) != current.triggers)
        .then(|| current.triggers.clone().unwrap_or_default())
}

fn sync_line(name: &str, decision: ReleaseDecision, saved: Option<io::Result<WorkflowDefinition>>) -> Option<String> {
    match (decision, saved) {
        (ReleaseDecision::Current, _) => None,
        (ReleaseDecision::HandEdited, _) => Some(format!(
            "attention: saved workflow {name} differs from every release text; left unchanged, save it by hand if wanted"
        )),
        (ReleaseDecision::Update, Some(Ok(_))) => Some(format!("saved workflow updated to the release text: {name}")),
        (ReleaseDecision::Update, Some(Err(error))) if error.to_string() == "workflow revision conflict" => Some(format!(
            "attention: saved workflow {name} changed during the release update (revision conflict); left unchanged"
        )),
        (ReleaseDecision::Update, Some(Err(error))) => Some(format!(
            "attention: saved workflow {name} was not updated to the release text: {error}"
        )),
        (ReleaseDecision::Update, None) => None,
    }
}

impl WorkflowRepository {
    fn release_sources_path(&self) -> PathBuf {
        self.path.with_extension("release-sources.json")
    }

    fn read_release_sources(&self) -> io::Result<BTreeMap<String, BTreeSet<String>>> {
        match fs::read(self.release_sources_path()) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(invalid_data),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error),
        }
    }

    fn write_release_sources(&self, sources: &BTreeMap<String, BTreeSet<String>>) -> io::Result<()> {
        let path = self.release_sources_path();
        let temporary = path.with_extension("json.tmp");
        fs::write(&temporary, serde_json::to_vec_pretty(sources).map_err(invalid_data)?)?;
        fs::rename(temporary, path)
    }

    /// Owner start: bring saved copies of the workflow files to the texts of this release.
    pub fn sync_release_workflows(&self) -> Vec<String> {
        let save = |name: &str, source: &str, revision, triggers| {
            self.save_source_with_triggers(name, source, Some(revision), triggers, None)
        };
        let mut lines = self.sync_release_sources_with(RELEASE_WORKFLOWS, &compiled_history(), &save);
        let name = "skill-review";
        if let Ok(file) = self.read()
            && !file.workflows.iter().any(|entry| entry.name == name)
            && !file.deleted_workflow_revisions.contains_key(name)
        {
            let source = include_str!("../../../workflows/skill-review.ts");
            lines.push(match save(name, source, 0, None) {
                Ok(_) => "saved skill-review with its schedule disabled".into(),
                Err(error) => format!("attention: skill-review not saved: {error}"),
            });
        }
        lines
    }

    pub(in crate::workflows) fn sync_release_sources_with(
        &self,
        release: &[(&str, &str)],
        history: &BTreeSet<String>,
        save: &Save<'_>,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let mut recorded = self.read_release_sources().unwrap_or_else(|error| {
            lines.push(format!("attention: the record of release workflow texts is unreadable and starts again: {error}"));
            BTreeMap::new()
        });
        let saved = match self.read() {
            Ok(file) => file.workflows.clone(),
            Err(error) => {
                lines.push(format!("attention: saved workflows were not compared with the release: {error}"));
                return lines;
            }
        };
        for (name, next) in release {
            let Some(current) = saved.iter().find(|item| item.name == *name) else { continue };
            let known = history.iter().chain(recorded.get(*name).into_iter().flatten()).cloned().collect();
            let decision = release_decision(&current.source, &known, next);
            let result = (decision == ReleaseDecision::Update)
                .then(|| save(name, next, current.revision, kept_triggers(current, next)));
            lines.extend(sync_line(name, decision, result));
        }
        let before = recorded.clone();
        for (name, next) in release {
            recorded.entry((*name).to_owned()).or_default().insert(release_source_hash(next));
        }
        if recorded != before
            && let Err(error) = self.write_release_sources(&recorded)
        {
            lines.push(format!("attention: the release workflow texts were not recorded: {error}"));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_decision_table() {
        let known = |texts: &[&str]| texts.iter().map(|text| release_source_hash(text)).collect::<BTreeSet<_>>();
        for (saved, history, next, expected) in [
            ("new", known(&[]), "new", ReleaseDecision::Current),
            ("new", known(&["old"]), "new", ReleaseDecision::Current),
            ("old", known(&["old"]), "new", ReleaseDecision::Update),
            ("older", known(&["old", "older"]), "new", ReleaseDecision::Update),
            ("manual", known(&["old", "new"]), "new", ReleaseDecision::HandEdited),
            ("old", known(&[]), "new", ReleaseDecision::HandEdited),
        ] {
            assert_eq!(release_decision(saved, &history, next), expected, "{saved} -> {next}");
        }
    }

    #[test]
    fn every_release_recipe_is_compiled_and_its_text_is_in_the_history() {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("workflows");
        let mut expected = fs::read_dir(&directory).unwrap()
            .filter_map(|entry| entry.ok()?.path().file_name()?.to_str()?.strip_suffix(".ts").map(str::to_owned))
            .collect::<Vec<_>>();
        // This recipe is embedded next to its Unix-only Rust host operations.
        #[cfg(unix)]
        expected.push(crate::workflows::memory_tidy::NAME.to_owned());
        expected.sort();
        let compiled = RELEASE_WORKFLOWS.iter().map(|(name, _)| (*name).to_owned()).collect::<Vec<_>>();
        assert_eq!(compiled, expected, "RELEASE_WORKFLOWS lists file-backed and embedded recipes");
        let history = compiled_history();
        for (name, source) in RELEASE_WORKFLOWS {
            let hash = release_source_hash(source);
            assert!(history.contains(&hash), "add `{hash} {name}` to crates/herder/workflows/history.sha256");
        }
    }
}
