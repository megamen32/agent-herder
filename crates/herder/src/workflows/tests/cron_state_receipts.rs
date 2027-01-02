use super::*;

#[tokio::test]
async fn cron_tick_admits_and_acknowledges_the_same_occurrence_once() {
    let directory = tempfile::tempdir().unwrap();
    let app = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
    let source = "export const on = {cron: '* * * * *'}; async function main() { return 42; }";
    app.workflows.save_source("sample", source, Some(0)).unwrap();
    let mut file = app.workflows.read_to_change().unwrap();
    let due = 1_799_999_999_999;
    file.automations[0].next_fire_at_ms = Some(due);
    app.workflows.write(&file).unwrap();

    // Both ticks observe the same occurrence, even at the end of a minute.
    app.tick_cron_automations_at(due);
    app.tick_cron_automations_at(due);
    let jobs = app.jobs.list().unwrap();
    assert_eq!(jobs.len(), 1);
    let automation = app.workflows.list_automations(Some("sample")).unwrap().remove(0);
    assert_eq!(automation.last_fired_at_ms, Some(due));
    assert_eq!(automation.last_run_id.as_deref(), Some(jobs[0].id.as_str()));
    assert_eq!(terminal(&app, &jobs[0].id).await.result, Some(json!(42)));
}


#[tokio::test]
async fn cron_tick_crossing_minute_admits_two_distinct_occurrences() {
    let directory = tempfile::tempdir().unwrap();
    let app = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
    let source = "export const on = {cron: '* * * * *'}; async function main() { return 42; }";
    app.workflows.save_source("sample", source, Some(0)).unwrap();
    let due = 1_799_999_999_999;
    let mut file = app.workflows.read_to_change().unwrap();
    file.automations[0].next_fire_at_ms = Some(due);
    app.workflows.write(&file).unwrap();
    app.tick_cron_automations_at(due);
    let first = app.jobs.list().unwrap();
    assert_eq!(first.len(), 1);
    let automation = app.workflows.list_automations(Some("sample")).unwrap().remove(0);
    assert_eq!(automation.last_fired_at_ms, Some(due));
    assert_eq!(automation.next_fire_at_ms, Some(due + 1));
    app.tick_cron_automations_at(due + 1);
    let jobs = app.jobs.list().unwrap();
    assert_eq!(jobs.len(), 2);
    assert_ne!(jobs[0].request_key, jobs[1].request_key);
    let automation = app.workflows.list_automations(Some("sample")).unwrap().remove(0);
    assert_eq!(automation.last_fired_at_ms, Some(due + 1));
    assert_ne!(automation.last_run_id.as_deref(), Some(first[0].id.as_str()));
    for job in jobs {
        assert_eq!(terminal(&app, &job.id).await.result, Some(json!(42)));
    }
}

#[test]
fn cron_claim_is_fenced_against_concurrent_definition_edit() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    let repo = WorkflowRepository::open(path.clone()).unwrap();
    let source = "export const on = {cron: '* * * * *'}; async function main() {}";
    let definition = repo.save_source("sample", source, Some(0)).unwrap();
    let due = repo.list_automations(Some("sample")).unwrap()[0].next_fire_at_ms.unwrap();
    let (claimed, edited) = std::sync::mpsc::sync_channel(0);
    let writer = std::thread::spawn(move || {
        edited.recv().unwrap();
        WorkflowRepository::open(path).unwrap()
            .save_source("sample", &format!("{source}\n// edited"), Some(definition.revision))
            .unwrap();
    });
    let occurrence = repo.claim_due_cron(due, |_| true).unwrap().remove(0);
    claimed.send(()).unwrap();
    writer.join().unwrap();
    let jobs = JobRegistry::open(directory.path().join("jobs.json")).unwrap();
    repo.admit_cron(&occurrence, &jobs, |_| panic!("admitted edited source")).unwrap();
    let edited_occurrence = repo.claim_due_cron(due, |_| true).unwrap().remove(0);
    repo.admit_cron(&edited_occurrence, &jobs, |_| Ok(cron_test_run(&occurrence))).unwrap();
    assert_eq!(repo.list_automations(Some("sample")).unwrap()[0].last_run_id, None);

    let path = repo.path.clone();
    let (claimed, disabled) = std::sync::mpsc::sync_channel(0);
    let writer = std::thread::spawn(move || {
        let (automation_ref, revision): (String, u64) = disabled.recv().unwrap();
        WorkflowRepository::open(path).unwrap()
            .set_automation(&automation_ref, revision, false).unwrap();
    });
    claimed.send((edited_occurrence.automation_ref.clone(), edited_occurrence.automation_revision)).unwrap();
    writer.join().unwrap();
    repo.admit_cron(&edited_occurrence, &jobs, |_| panic!("admitted disabled automation")).unwrap();
    assert_eq!(repo.list_automations(Some("sample")).unwrap()[0].last_run_id, None);
}

#[tokio::test]
async fn tick_recovers_durable_queued_run_once() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let source = compile_workflow("export default async function main() { return 42; }").unwrap();
    let run = app.jobs.admit("workflow", "queued-fixture", None, Some(json!({
        "workflow": "sample", "args": null, "source": source,
    })), |_| false).unwrap().0;
    app.tick();
    app.tick();
    assert_eq!(terminal(&app, &run.id).await.result, Some(json!(42)));
    assert_eq!(app.jobs.list().unwrap().len(), 1);
}

#[test]
fn state_receipt_rejects_changed_payload_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("owner.db");
    let app = WorkflowApplication::open(&path).unwrap();
    let original = app.workflows.set_state("sample", "cursor", json!(1), false, None, None, None, "key").unwrap();
    drop(app);
    let app = WorkflowApplication::open(&path).unwrap();
    assert_eq!(app.workflows.set_state("sample", "cursor", json!(1), false, None, None, None, "key").unwrap().revision, original.revision);
    let changed = app.workflows.set_state("sample", "cursor", json!(2), false, None, None, None, "key");
    assert_eq!(changed.unwrap_err().kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn state_receipt_without_fingerprint_is_a_conflict() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("owner.db");
    let app = WorkflowApplication::open(&path).unwrap();
    app.workflows.set_state("sample", "cursor", json!(1), false, None, None, None, "key").unwrap();
    let mut file = app.workflows.read_to_change().unwrap();
    file.state_receipt_fingerprints.clear();
    app.workflows.write(&file).unwrap();
    drop(app);
    let app = WorkflowApplication::open(&path).unwrap();
    let replay = app.workflows.set_state("sample", "cursor", json!(2), false, None, None, None, "key");
    assert_eq!(replay.unwrap_err().kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn cron_explicit_triggers_survive_source_edits_and_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    let repo = WorkflowRepository::open(path.clone()).unwrap();
    let source = "export const on = {cron: '* * * * *'}; async function main() {}";
    let triggers = workflow_triggers_from_source(source);
    let definition = repo.save_source_with_triggers("sample", source, Some(0), triggers.clone(), None).unwrap();
    let before = repo.list_automations(Some("sample")).unwrap();
    drop(repo);

    let repo = WorkflowRepository::open(path).unwrap();
    let edited = repo.save_source("sample", "async function main() { return 42; }", Some(definition.revision)).unwrap();
    assert_eq!(edited.triggers, triggers);
    assert_eq!(repo.list_automations(Some("sample")).unwrap(), before);
    let cleared = repo.save_source_with_triggers("sample", source, Some(edited.revision), Some(vec![]), None).unwrap();
    repo.save_source("sample", &format!("{source}\n// edit"), Some(cleared.revision)).unwrap();
    assert!(repo.list_automations(Some("sample")).unwrap().is_empty());
}

#[tokio::test]
async fn immediate_effect_retries_failed_intent_and_receipt_writes_without_redispatch() {
    let directory = tempfile::tempdir().unwrap();
    let mut app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let attempts = Arc::clone(&writes);
    app.immediate_test_write = Some(Arc::new(move || !matches!(attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst), 0 | 2)));
    let effects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&effects);
    app.immediate_test_effect = Some(Arc::new(move || { count.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
    let source = "async function main() { return await http({url:'https://example.com'}); }";
    let run = app.start_run("test".into(), source.into(), Value::Null).unwrap();
    let done = terminal(&app, &run.id).await;
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(effects.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 4);
}

#[tokio::test]
async fn save_preserves_explicit_mcp_triggers() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let trigger = catalog::WorkflowTrigger { cron: Some("0 9 * * *".into()), webhook: None, resource: None };
    let response = app.call(&principal(), catalog::Request::Workflow(catalog::Workflow::Save { instance_ref: None, name: "explicit".into(), source: Some("async function main() {}".into()), triggers: Some(vec![trigger.clone()]), expected_revision: Some(0), keep_days: None })).await.unwrap();
    assert_ne!(response.is_error, Some(true));
    assert_eq!(app.workflows.get("explicit").unwrap().unwrap().triggers, Some(vec![trigger]));
    assert_eq!(app.workflows.list_automations(Some("explicit")).unwrap().len(), 1);
}

#[tokio::test]
async fn http_cookie_response_value_is_redacted_from_body_and_headers() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let run = app.jobs.admit("workflow", "cookie-test", None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
    let response = RawHttpResponse { status: 200, headers: BTreeMap::from([("x-echo".into(), vec!["cookie-secret".into()])]), cookies: vec![("sid".into(), "cookie-secret".into())], text: "{\"cookie\":\"cookie-secret\"}".into(), secrets: vec![] };
    let projected = app.project_http_response(&run.id, "0:http", None, response).unwrap();
    assert!(!projected.to_string().contains("cookie-secret"));
    assert_eq!(projected["cookies"], json!([]));
    assert!(app.workflows.list_state("sample").unwrap().is_empty());
}

#[test]
fn http_grant_uses_the_existing_mcp_state_dto() {
    let request = catalog::dispatch("workflow_state_set", json!({
        "name":"sample", "key":"auth", "value":"credential", "secret":true,
        "metadata":{"httpOrigin":"https://example.com"},
    })).unwrap();
    let catalog::Request::Workflow(catalog::Workflow::StateSet { name, key, value, secret, metadata, .. }) = request.request else {
        panic!("expected workflow state set");
    };
    let directory = tempfile::tempdir().unwrap();
    let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let state = repo.set_state(&name, &key, value, secret, metadata, None, None, "grant").unwrap();
    assert!(state.value.is_none());
    let reference = state.secret_ref.unwrap();
    assert_eq!(repo.resolve_secret(&name, "https://example.com", &reference, 1).unwrap().as_deref(), Some("credential"));
    assert!(repo.resolve_secret(&name, "https://example.com:8443", &reference, 1).unwrap().is_none());
}

#[tokio::test]
async fn http_cookies_are_isolated_by_run() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let definition = app.workflows.save_source("sample", "async function main() {}", Some(0)).unwrap();
    let origin = "https://example.com";
    let mut refs = Vec::new();
    for value in ["first", "second"] {
        let run = app.jobs.admit("workflow", value, None, Some(json!({"workflow":"sample","definition_revision":definition.revision})), |_| false).unwrap().0;
        let response = RawHttpResponse { status: 200, headers: BTreeMap::new(), cookies: vec![("sid".into(), value.into())], text: String::new(), secrets: vec![] };
        refs.push(app.project_http_response(&run.id, "0:http", Some(origin), response).unwrap()["cookies"][0]["value"]["secretRef"].as_str().unwrap().to_owned());
    }
    assert_ne!(refs[0], refs[1]);
    let identity = ("sample".into(), definition.revision);
    assert_eq!(app.resolve_secret_ref(&identity, origin, &refs[0]).unwrap(), "first");
    assert_eq!(app.resolve_secret_ref(&identity, origin, &refs[1]).unwrap(), "second");
    assert!(app.resolve_secret_ref(&("other".into(), definition.revision), origin, &refs[0]).is_err());
    assert!(app.resolve_secret_ref(&identity, "https://other.example", &refs[0]).is_err());
    assert!(app.resolve_secret_ref(&identity, origin, "env:PATH").is_err());
    app.workflows.delete("sample", definition.revision).unwrap();
    assert!(app.resolve_secret_ref(&identity, origin, &refs[0]).is_err());
}

#[tokio::test]
async fn state_set_rejects_invalid_expected_revision() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let run = app.jobs.admit("workflow", "revision-test", None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
    let call = PendingCall { key: "0:state.set".into(), kind: "state.set".into(), args: json!({"key":"cursor","value":1,"expectedRevision":-1}), issued_rev: 0 };
    assert!(app.execute_state(&run.id, &call).is_err());
    assert!(app.workflows.list_state("sample").unwrap().is_empty());
}

#[tokio::test]
async fn deleted_workflow_recreation_never_reuses_revision() {
    let directory = tempfile::tempdir().unwrap();
    let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let first = repo.save_source("sample", "async function main() {}", Some(0)).unwrap();
    repo.delete("sample", first.revision).unwrap();
    let next = repo.save_source("sample", "async function main() {}", Some(0)).unwrap();
    assert!(next.revision > first.revision);
    assert!(repo.delete("sample", first.revision).is_err());
}

#[tokio::test]
async fn selected_workflow_cannot_admit_after_same_source_recreation() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let source = "async function main() { return 42; }";
    let selected = app.workflows.save_source("sample", source, Some(0)).unwrap();
    app.workflows.delete("sample", selected.revision).unwrap();
    let current = app.workflows.save_source("sample", source, Some(0)).unwrap();
    assert!(app.start_selected_workflow(selected, Value::Null, None, None).is_err());
    assert!(app.jobs.list().unwrap().is_empty());
    let run = app.start_selected_workflow(current, Value::Null, None, None).unwrap();
    assert_eq!(terminal(&app, &run.id).await.state, JobState::Completed);
}

#[test]
fn state_receipt_survives_later_write_and_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    let repo = WorkflowRepository::open(&path).unwrap();
    let first = repo.set_state("sample", "cursor", json!(1), false, None, None, None, "request-1").unwrap();
    repo.set_state("sample", "cursor", json!(2), false, None, None, None, "request-2").unwrap();
    let repo = WorkflowRepository::open(&path).unwrap();
    let replay = repo.set_state("sample", "cursor", json!(1), false, None, None, None, "request-1").unwrap();
    assert_eq!(replay, first);
    assert_eq!(repo.list_state("sample").unwrap()[0].value, Some(json!(2)));
}

#[test]
fn receipts_of_a_rewritten_state_do_not_keep_its_old_values() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    let repo = WorkflowRepository::open(&path).unwrap();
    let value = |step: usize| json!(vec![format!("tree-{step}"); 5_000]);
    let metadata = |step: usize| Some(json!({"step": step}));
    let first = repo.set_state("sweep", "works", value(0), false, metadata(0), None, None, "step-0").unwrap();
    let one = fs::metadata(&path).unwrap().len();
    for step in 1..20 {
        repo.set_state("sweep", "works", value(step), false, metadata(step), None, None, &format!("step-{step}")).unwrap();
    }
    let all = fs::metadata(&path).unwrap().len();
    assert!(all < one * 2, "20 writes of one value of {one} bytes left {all} bytes");
    let repo = WorkflowRepository::open(&path).unwrap();
    assert_eq!(repo.set_state("sweep", "works", value(0), false, metadata(0), None, None, "step-0").unwrap(), first);
}

#[test]
fn an_unchanged_store_is_parsed_once_for_all_its_owners() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    let (one, two) = (WorkflowRepository::open(&path).unwrap(), WorkflowRepository::open(&path).unwrap());
    one.save_source("sample", "async function main() {}", Some(0)).unwrap();
    let before = one.parses();
    for step in 1..=5 {
        one.set_state("sample", "cursor", json!(step), false, None, None, None, &format!("step-{step}")).unwrap();
        for _ in 0..10 {
            assert_eq!(two.list_state("sample").unwrap()[0].value, Some(json!(step)));
            assert_eq!(one.get("sample").unwrap().unwrap().revision, 1);
        }
    }
    assert!(one.parses() - before <= 6, "{} parses for 5 changes", one.parses() - before);
    assert_eq!(one.parses(), two.parses());
}

#[test]
fn recreated_workflow_does_not_inherit_state() {
    let directory = tempfile::tempdir().unwrap();
    let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let first = repo.save_source("sample", "async function main() {}", Some(0)).unwrap();
    repo.set_state("sample", "cursor", json!(1), false, None, None, None, "request-1").unwrap();
    repo.delete("sample", first.revision).unwrap();
    repo.save_source("sample", "async function main() {}", Some(0)).unwrap();
    assert!(repo.list_state("sample").unwrap().is_empty());
    repo.set_state("sample", "cursor", json!(2), false, None, None, None, "request-1").unwrap();
    assert!(repo.set_state_for_revision("sample", "cursor", json!(3), false, None, None, Some("old"), "old-write", Some(first.revision), true).is_err());
    let current = repo.list_state("sample").unwrap()[0].revision;
    assert!(repo.delete_state_for_revision("sample", "cursor", current, Some("old-delete"), Some(first.revision)).is_err());
    assert_eq!(repo.list_state("sample").unwrap()[0].value, Some(json!(2)));
}

#[test]
fn resumed_http_credential_lookup_requires_the_original_definition_lifetime() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let app = WorkflowApplication::open(&database).unwrap();
    let origin = "https://example.com";
    let source = "async function main() {}";
    let original = app.workflows.save_source("sample", source, Some(0)).unwrap();
    let grant = |value| {
        app.workflows.set_state("sample", "credential", json!(value), true,
            Some(json!({"httpOrigin":origin})), None, None, value).unwrap().secret_ref.unwrap()
    };
    let reference = grant("fake-original");
    app.workflows.delete("sample", original.revision).unwrap();
    let replacement = app.workflows.save_source("sample", source, Some(0)).unwrap();
    assert_eq!(grant("fake-replacement"), reference);
    let admit = |key, metadata| {
        app.jobs.admit("workflow", key, None, Some(metadata), |_| false).unwrap().0.id
    };
    let old = admit("old", json!({"workflow":"sample","definition_revision":original.revision}));
    let legacy = admit("legacy", json!({"workflow":"sample"}));
    let current = admit("current", json!({"workflow":"sample","definition_revision":replacement.revision}));
    drop(app);
    let app = WorkflowApplication::open(&database).unwrap();
    let resolve = |id: &str| {
        let identity = app.workflow_identity_for_run(id)?;
        app.resolve_secret_ref(&identity, origin, &reference)
    };
    assert!(resolve(&old).is_err());
    assert!(resolve(&legacy).is_err());
    assert_eq!(resolve(&current).unwrap(), "fake-replacement");
}

#[test]
fn resumed_state_reads_require_the_original_definition_lifetime() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let app = WorkflowApplication::open(&database).unwrap();
    let source = "async function main() {}";
    let original = app.workflows.save_source("sample", source, Some(0)).unwrap();
    let admit = |key, metadata| {
        app.jobs.admit("workflow", key, None, Some(metadata), |_| false).unwrap().0.id
    };
    let old = admit("old", json!({"workflow":"sample","definition_revision":original.revision}));
    let legacy = admit("legacy", json!({"workflow":"sample"}));
    app.workflows.delete("sample", original.revision).unwrap();
    let replacement = app.workflows.save_source("sample", source, Some(0)).unwrap();
    let current = admit("current", json!({"workflow":"sample","definition_revision":replacement.revision}));
    app.workflows.save_source("sample", source, Some(replacement.revision)).unwrap();
    app.workflows.set_state("sample", "cursor", json!(42), false, None, None, None, "fake-write").unwrap();
    drop(app);
    let app = WorkflowApplication::open(&database).unwrap();
    for kind in ["state.get", "state.list"] {
        let call = PendingCall { key: format!("0:{kind}"), kind: kind.into(), args: json!({"key":"cursor"}), issued_rev: 0 };
        assert!(app.execute_state(&old, &call).is_err(), "{kind} accepted a deleted lifetime");
        assert!(app.execute_state(&legacy, &call).is_err(), "{kind} accepted a legacy run");
        assert!(!app.execute_state(&current, &call).unwrap().is_null());
    }
}

#[tokio::test]
async fn state_replay_keeps_the_original_write_key_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let mut app = WorkflowApplication::open(&database).unwrap();
    let raw_source = "async function main() { const key = await state.get('pointer'); await state.set(String(key), 42); }";
    let definition = app.workflows.save_source("sample", raw_source, Some(0)).unwrap();
    let source = compile_workflow(raw_source).unwrap();
    let pointer = |app: &WorkflowApplication, key: &str| {
        app.workflows.set_state("sample", "pointer", json!(key), false, None, None, None, key).unwrap();
    };
    pointer(&app, "original");
    app.immediate_test_effect = Some(Arc::new(|| panic!("simulated crash after state write")));
    let run = app.jobs.admit("workflow", "state-replay", None, Some(json!({"workflow":"sample", "source":source, "definition_revision":definition.revision})), |_| false).unwrap().0;
    app.jobs.update(&run.id, |job| job.state = JobState::Running).unwrap();
    let task_app = app.clone_for_task();
    let id = run.id.clone();
    assert!(tokio::spawn(async move { task_app.advance(id, source, Journal::new()).await }).await.is_err());
    assert_eq!(app.workflows.state_value("sample", "original", definition.revision).unwrap(), Some(json!(42)));
    drop(app);
    let reopened = WorkflowApplication::open(&database).unwrap();
    pointer(&reopened, "replacement");
    reopened.tick();
    assert_eq!(terminal(&reopened, &run.id).await.state, JobState::Completed);
    assert_eq!(reopened.workflows.state_value("sample", "replacement", definition.revision).unwrap(), None);
}

#[test]
fn cookie_capture_overflow_preserves_the_entire_store() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let definition = app.workflows.save_source("sample", "async function main() {}", Some(0)).unwrap();
    let origin = "https://example.com";
    let run = app.jobs.admit("workflow", "cookie-overflow", None, Some(json!({
        "workflow": "sample", "definition_revision": definition.revision,
    })), |_| false).unwrap().0;
    for index in 0..63 {
        app.workflows.set_state("sample", &format!("__http_cookie/fixture/{index}"), json!("existing"), true,
            Some(json!({"httpOrigin": origin, "definitionRevision": definition.revision})), None, None, "fixture").unwrap();
    }
    let before = fs::read(&app.workflows.path).unwrap();
    let response = RawHttpResponse { status: 200, headers: Default::default(), text: String::new(), secrets: Vec::new(),
        cookies: vec![("first".into(), "one".into()), ("second".into(), "two".into())] };
    assert!(app.project_http_response(&run.id, "call", Some(origin), response).is_err());
    assert_eq!(fs::read(&app.workflows.path).unwrap(), before);
}

#[test]
fn immediate_admission_decisions_are_data_only() {
    use ImmediateAdmissionDecision::*;
    for (state, busy, intent, expected) in [
        (JobState::Running, false, false, Dispatch),
        (JobState::Running, true, true, Busy),
        (JobState::Running, false, true, Unconfirmed),
        (JobState::Cancelling, false, false, Stopped),
        (JobState::Cancelling, false, true, Stopped),
        (JobState::Cancelled, false, false, Stopped),
        (JobState::Interrupted, false, true, Stopped),
        (JobState::Failed, false, false, Stopped),
    ] {
        assert_eq!(immediate_admission_decision(state == JobState::Running, busy, intent), expected);
    }
}

#[test]
fn immediate_reconciliation_keeps_unknown_outcomes_out_of_cancelled() {
    for (intent, answer, expected) in [
        (false, None, JobState::Cancelled),
        (true, None, JobState::Failed),
        (true, Some(json!({"ok":true,"value":null})), JobState::Cancelled),
        (true, Some(json!({"ok":false,"error":"known refusal"})), JobState::Cancelled),
        (true, Some(json!({"ok":false,"error":UNCONFIRMED_EXTERNAL_EFFECT})), JobState::Failed),
    ] {
        let mut journal = serde_json::Map::new();
        if let Some(answer) = answer { journal.insert("call".into(), answer); }
        let mut job = JobRecord {
            id:"run".into(), kind:"workflow".into(), request_key:"key".into(),
            state:JobState::Cancelling, created_at_ms:1, updated_at_ms:2, owner_session_id:None,
            progress:0, status_message:None, metadata:None, error:None,
            result:Some(json!({"journal":journal,"pending":[{"key":"call","kind":"browser","args":{}}],
                "dispatch":{"call":{"immediate_intent":intent}}})),
        };
        if immediate_requires_reconciliation(&job) {
            mark_immediate_reconciliation(&mut job);
            assert!(finalization_drains_ai(&job));
            // A repeated explicit STOP may erase the first marker; durable
            // intent/receipt evidence must still choose Failed at the end.
            job.metadata.as_mut().unwrap().as_object_mut().unwrap().remove("native_finalization");
            assert!(immediate_requires_reconciliation(&job));
            mark_immediate_reconciliation(&mut job);
        }
        native_exec::finish_cancellation(&mut job);
        assert_eq!(job.state, expected);
        if expected == JobState::Failed {
            assert_eq!(job.error.as_deref(), Some(UNCONFIRMED_EXTERNAL_EFFECT));
        }
    }
}

#[test]
fn browser_error_mapping_uses_the_shared_host_barrier() {
    use crate::application::fleet::relay::RelayCallFailure::*;
    for (failure, expected) in [
        (BeforeAdmission("gptadmin_context_missing"), "gptadmin_context_missing"),
        (BeforeAdmission("gptadmin_deadline"), "gptadmin_deadline"),
        (OutcomeUnknown("gptadmin_deadline"), UNCONFIRMED_EXTERNAL_EFFECT),
        (OutcomeUnknown("gptadmin_rpc_failed"), UNCONFIRMED_EXTERNAL_EFFECT),
    ] {
        assert_eq!(browser_relay_outcome(Err(failure)), Err(expected.to_owned()));
    }
    assert_eq!(browser_relay_outcome(Ok(json!({"receipt":"confirmed"}))), Ok(json!({"receipt":"confirmed"})));
}

#[test]
fn immediate_admission_and_receipt_preserve_integrated_observations() {
    for stable_exec_order in [false, true] {
        let call = PendingCall {
            key: "browser".into(), kind: "browser".into(), args: json!({"tool":"effect"}), issued_rev: 0,
        };
        let mut child = JournalValue::Ok {
            ok: true, value: json!("durable child"), rev: 7, issued_rev: 3,
        };
        if stable_exec_order {
            child = JournalValue::Sequenced {
                settlement: JournalSettlement { order: 4, result: Box::new(child) },
            };
        }
        let current = json!({
            "source":"compiled", "journal":{"child":child},
            "pending":[
                {"key":"child","kind":"agent.run","args":{"prompt":"durable"},"issued_rev":2},
                {"key":"browser","kind":"browser","args":{"tool":"effect"},"issued_rev":5}
            ],
            "dispatch":{"child":{"session_ref":"durable-session","delivery_key":"exact-delivery"}},
            "artifacts":{"proof":"keep"}, "generations":{"child":4},
            "stable_exec_order":stable_exec_order,
        });
        let snapshot = json!({
            "source":"compiled", "journal":{
                "child":{"ok":true,"value":"stale child","rev":1,"issued_rev":0},
                "local":{"ok":true,"value":"local report","rev":6,"issued_rev":3}
            },
            "pending":[call],
            "dispatch":{"child":{"session_ref":"stale-session","delivery_key":"stale-delivery"},
                "browser":{"immediate_intent":true}},
            "artifacts":{}, "generations":{}, "stable_exec_order":stable_exec_order,
        });
        let mut admitted = immediate_intent_snapshot(Some(&current), &snapshot, &call.key, stable_exec_order).unwrap();
        for field in ["artifacts", "generations"] {
            assert_eq!(admitted[field], current[field]);
        }
        assert_eq!(admitted["dispatch"]["child"], current["dispatch"]["child"]);
        assert_eq!(admitted["pending"], current["pending"]);
        assert_eq!(admitted["journal"]["child"], current["journal"]["child"]);
        let mut journal: Journal = serde_json::from_value(admitted["journal"].clone()).unwrap();
        assert_eq!(journal["local"].revision(), 8);
        assert_eq!(journal["local"].issued_revision(), 3);
        let mut fresh_current = current.clone();
        fresh_current["pending"].as_array_mut().unwrap().remove(1);
        let mut fresh_snapshot = snapshot.clone();
        fresh_snapshot["pending"][0]["issued_rev"] = json!(6);
        let rebased = immediate_intent_snapshot(Some(&fresh_current), &fresh_snapshot, &call.key, stable_exec_order).unwrap();
        assert_eq!(rebased["pending"][1]["issued_rev"], 8);
        assert_eq!(rebased["pending"][0], current["pending"][0]);
        // A sibling receipt can arrive after admission and before this
        // effect's receipt. Its identity and settlement must remain exact.
        let mut concurrent = JournalValue::Ok {
            ok: true, value: json!("new sibling"), rev: 20, issued_rev: 4,
        };
        if stable_exec_order {
            concurrent = JournalValue::Sequenced {
                settlement: JournalSettlement { order: 10, result: Box::new(concurrent) },
            };
        }
        journal.insert("concurrent".into(), concurrent.clone());
        admitted["journal"] = json!(journal);
        admitted["dispatch"]["child"]["last_message_id"] = json!("new observation");
        let answer = JournalValue::Ok { ok: true, value: json!("receipt"), rev: 0, issued_rev: 0 };
        let saved = immediate_receipt_journal(&admitted, &call, &answer, stable_exec_order).unwrap();
        assert_eq!(saved["child"], child);
        assert_eq!(saved["concurrent"], concurrent);
        assert_eq!(saved["local"], journal["local"]);
        assert_eq!(saved["browser"].revision(), 21);
        assert_eq!(saved["browser"].issued_revision(), 5);
        assert_eq!(matches!(saved["browser"], JournalValue::Sequenced { .. }), stable_exec_order);
        if let JournalValue::Sequenced { settlement } = &saved["browser"] {
            assert_eq!(settlement.order, 11);
        }
        admitted["journal"] = json!(saved);
        let repeated = JournalValue::Err {
            ok: false, error: UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 0, issued_rev: 0,
        };
        assert_eq!(immediate_receipt_journal(&admitted, &call, &repeated, stable_exec_order), Some(saved));
        assert_eq!(admitted["dispatch"]["child"]["last_message_id"], "new observation");
        let mut conflict = snapshot.clone();
        conflict["pending"][0]["args"] = json!({"tool":"different effect"});
        assert!(immediate_intent_snapshot(Some(&current), &conflict, &call.key, stable_exec_order).is_none());
    }
}
