use super::*;
use std::collections::BTreeSet;

const OLD: &str = "export const on = {cron: '1 * * * *'}; async function main() { return 1; }";
const NEW: &str = "export const on = {cron: '2 * * * *'}; async function main() { return 2; }";
const MANUAL: &str = "export const on = {cron: '1 * * * *'}; async function main() { return 3; }";

fn history(texts: &[&str]) -> BTreeSet<String> {
    texts.iter().map(|text| release_source_hash(text)).collect()
}

fn save(repository: &WorkflowRepository) -> impl Fn(&str, &str, u64, Option<Vec<catalog::WorkflowTrigger>>) -> io::Result<WorkflowDefinition> + '_ {
    move |name, source, revision, triggers| repository.save_source_with_triggers(name, source, Some(revision), triggers, None)
}

#[test]
fn release_sync_updates_an_unchanged_copy_and_keeps_schedule_state_and_back_restores_it() {
    let directory = tempfile::tempdir().unwrap();
    let repository = WorkflowRepository::open(directory.path().join("owner.workflows.json")).unwrap();
    let saved = repository.save_source("daily", OLD, Some(0)).unwrap();
    repository.set_state("daily", "cursor", json!(7), false, None, None, None, "test").unwrap();
    let mut file = repository.read_to_change().unwrap();
    file.automations[0].enabled = false;
    file.automations[0].next_fire_at_ms = None;
    repository.write(&file).unwrap();
    let automations = repository.list_automations(Some("daily")).unwrap();

    let lines = repository.sync_release_sources_with(&[("daily", NEW), ("absent", NEW)], &history(&[OLD, NEW]), &save(&repository));

    assert_eq!(lines, vec!["saved workflow updated to the release text: daily".to_owned()]);
    let current = repository.get("daily").unwrap().unwrap();
    assert_eq!(current.source, NEW);
    assert_eq!(current.revision, saved.revision + 1);
    assert_eq!(current.triggers, saved.triggers, "the schedule stays as it was");
    let after = repository.list_automations(Some("daily")).unwrap();
    assert_eq!(after.len(), automations.len());
    assert_eq!(after[0].enabled, automations[0].enabled);
    assert_eq!(after[0].next_fire_at_ms, automations[0].next_fire_at_ms);
    assert_eq!(after[0].trigger, automations[0].trigger);
    assert_eq!(repository.list_state("daily").unwrap()[0].value, Some(json!(7)));
    assert!(repository.get("absent").unwrap().is_none(), "an unsaved workflow is not created");
    assert!(repository.sync_release_sources_with(&[("daily", NEW)], &history(&[OLD, NEW]), &save(&repository)).is_empty());

    // `back`: the older binary does not know the newer text; the store remembers it was a release text.
    let lines = repository.sync_release_sources_with(&[("daily", OLD)], &history(&[OLD]), &save(&repository));
    assert_eq!(lines, vec!["saved workflow updated to the release text: daily".to_owned()]);
    let restored = repository.get("daily").unwrap().unwrap();
    assert_eq!(restored.source, OLD);
    assert_eq!(restored.triggers, saved.triggers);
    assert_eq!(repository.list_state("daily").unwrap()[0].value, Some(json!(7)));
}

#[test]
fn release_sync_leaves_a_hand_edited_copy_and_names_it() {
    let directory = tempfile::tempdir().unwrap();
    let repository = WorkflowRepository::open(directory.path().join("owner.workflows.json")).unwrap();
    let saved = repository.save_source("daily", MANUAL, Some(0)).unwrap();

    let lines = repository.sync_release_sources_with(&[("daily", NEW)], &history(&[OLD, NEW]), &save(&repository));

    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with("attention: saved workflow daily "), "{lines:?}");
    assert_eq!(repository.get("daily").unwrap().unwrap(), saved);
}

#[test]
fn release_sync_reports_a_revision_conflict_without_failing() {
    let directory = tempfile::tempdir().unwrap();
    let repository = WorkflowRepository::open(directory.path().join("owner.workflows.json")).unwrap();
    let saved = repository.save_source("daily", OLD, Some(0)).unwrap();
    let calls = AtomicUsize::new(0);
    let conflict = |_: &str, _: &str, _: u64, _: Option<Vec<catalog::WorkflowTrigger>>| -> io::Result<WorkflowDefinition> {
        calls.fetch_add(1, Ordering::SeqCst);
        Err(io::Error::new(io::ErrorKind::InvalidInput, "workflow revision conflict"))
    };

    let lines = repository.sync_release_sources_with(&[("daily", NEW)], &history(&[OLD, NEW]), &conflict);

    assert_eq!(calls.load(Ordering::SeqCst), 1, "a conflict is not retried");
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with("attention: saved workflow daily ") && lines[0].contains("conflict"), "{lines:?}");
    assert_eq!(repository.get("daily").unwrap().unwrap(), saved);
}
