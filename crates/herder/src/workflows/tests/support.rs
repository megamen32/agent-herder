use super::*;

pub(super) fn add(journal: &mut Journal, key: &str, value: Value) {
    journal.insert(
        key.into(),
        JournalValue::Ok {
            ok: true,
            value,
            rev: 0,
            issued_rev: 0,
        },
    );
}

pub(super) fn cron_test_run(occurrence: &CronOccurrence) -> JobRecord {
    JobRecord {
        id: "run".into(),
        kind: "workflow".into(),
        request_key: "key".into(),
        state: JobState::Completed,
        created_at_ms: 1,
        updated_at_ms: 1,
        owner_session_id: None,
        progress: 100,
        status_message: None,
        result: None,
        metadata: Some(json!({
            "args": occurrence.event(),
            "definition_revision": occurrence.definition_revision,
            "cron_automation_revision": occurrence.automation_revision,
        })),
        error: None,
    }
}
