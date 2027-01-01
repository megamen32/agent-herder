use super::*;

#[test]
fn legacy_cron_requires_explicit_activation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    fs::write(&path, json!({"workflows":[{
        "name":"sample", "source":"export const on = {cron: '* * * * *'}; export default async function main() {}", "builtin":false
    }]}).to_string()).unwrap();
    let repo = WorkflowRepository::open(path).unwrap();
    let row = repo.list_automations(Some("sample")).unwrap().remove(0);
    assert!(!row.enabled);
    assert_eq!(row.next_fire_at_ms, None);
    assert!(repo.set_automation(&row.automation_ref, row.revision, true).unwrap().next_fire_at_ms.is_some());
}

#[test]
fn legacy_mixed_trigger_keeps_webhook_without_arming_cron() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    fs::write(&path, json!({"workflows":[{
        "name":"sample", "source":"export const on = {cron: '* * * * *', webhook: {provider: 'github', event: 'push'}}; async function main() {}", "builtin":false
    }]}).to_string()).unwrap();
    let repo = WorkflowRepository::open(path.clone()).unwrap();
    let row = repo.list_automations(Some("sample")).unwrap().remove(0);
    assert!(row.trigger.webhook.is_some());
    assert!(row.enabled);
    assert_eq!(row.next_fire_at_ms, None);
    assert_eq!(repo.webhook_workflows(&json!({"source":"github","event":"push"})).unwrap().len(), 1);
    let repo = WorkflowRepository::open(path).unwrap();
    assert_eq!(repo.list_automations(Some("sample")).unwrap(), vec![row.clone()]);
    let definition = repo.get("sample").unwrap().unwrap();
    repo.save_source("sample", &definition.source.replace("* * * * *", "*/5 * * * *"), Some(definition.revision)).unwrap();
    let edited = repo.list_automations(Some("sample")).unwrap().remove(0);
    assert_eq!(edited.next_fire_at_ms, None);
    assert!(repo.set_automation(&edited.automation_ref, edited.revision, true).unwrap().next_fire_at_ms.is_some());
}

#[tokio::test]
async fn cron_and_manual_admissions_are_disjoint() {
    let directory = tempfile::tempdir().unwrap();
    let app = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
    let source = "export const on = {cron: '* * * * *'}; async function main() { return 42; }";
    app.workflows.save_source("sample", source, Some(0)).unwrap();
    let mut file = app.workflows.read_to_change().unwrap();
    let due = unix_ms();
    file.automations[0].next_fire_at_ms = Some(due);
    app.workflows.write(&file).unwrap();
    let occurrence = app.workflows.claim_due_cron(due).unwrap().remove(0);
    let event = occurrence.event();
    let manual = app.admit_workflow_run("sample".into(), source.into(), event.clone(), None, None, None).unwrap();
    app.tick_cron_automations();
    let automation = app.workflows.list_automations(Some("sample")).unwrap().remove(0);
    let cron_id = automation.last_run_id.unwrap();
    assert_ne!(cron_id, manual.id);
    assert_eq!(app.admit_workflow_run("sample".into(), source.into(), event, None, None, None).unwrap().id, manual.id);
    assert_eq!(terminal(&app, &cron_id).await.result, Some(json!(42)));
    assert_eq!(terminal(&app, &manual.id).await.result, Some(json!(42)));
}

#[test]
fn legacy_definition_is_migrated_to_revision_and_automation_records() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    fs::write(
        &path,
        serde_json::to_vec(&json!({"workflows":[{
            "name":"legacy-hook",
            "source":"export const on = { webhook: { source: 'test', event: 'push' } };\nexport default async function main() { return 'ok'; }",
            "triggers":[{"webhook":{"source":"test","event":"push"},"cron":null}],
            "builtin":false
        }]}))
        .unwrap(),
    )
    .unwrap();

    let repository = WorkflowRepository::open(path).unwrap();
    assert_eq!(repository.revisions("legacy-hook").unwrap().len(), 1);
    assert_eq!(
        repository
            .list_automations(Some("legacy-hook"))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn state_is_revisioned_idempotent_and_redacted_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    let repository = WorkflowRepository::open(&path).unwrap();
    let first = repository
        .set_state(
            "release",
            "cursor",
            json!({"sha":"abc"}),
            false,
            Some(json!({"source":"github"})),
            None,
            Some("run-1"),
            "run-1:0:state.set",
        )
        .unwrap();
    let replay = repository
        .set_state(
            "release",
            "cursor",
            json!({"sha":"abc"}),
            false,
            Some(json!({"source":"github"})),
            None,
            Some("run-1"),
            "run-1:0:state.set",
        )
        .unwrap();
    assert_eq!(replay.revision, first.revision);
    repository
        .set_state(
            "release",
            "token",
            json!("never-return-this"),
            true,
            None,
            None,
            Some("run-2"),
            "run-2:0:state.set",
        )
        .unwrap();

    let reopened = WorkflowRepository::open(path).unwrap();
    let state = reopened.list_state("release").unwrap();
    assert_eq!(state[0].value, Some(json!({"sha":"abc"})));
    assert_eq!(state[0].last_writer_run.as_deref(), Some("run-1"));
    assert_eq!(state[1].value, None);
    assert!(state[1].redacted);
    assert!(state[1].secret_ref.is_some());
    assert!(
        !serde_json::to_string(&state)
            .unwrap()
            .contains("never-return-this")
    );
}

#[tokio::test]
async fn invalid_cron_is_not_reported_as_revision_conflict() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let response = app.call(&principal(), catalog::Request::Workflow(catalog::Workflow::Save { instance_ref:None, name:"invalid".into(), source:Some("export const on = {cron:'invalid'}; async function main() {}".into()), triggers:None, expected_revision:Some(0), keep_days:None })).await.unwrap();
    assert_eq!(response.structured_content.unwrap()["code"], "workflow_invalid_definition");
}

#[tokio::test]
async fn manual_run_attempts_are_distinct_but_retries_are_idempotent() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let source = "async function main() { return 1; }";
    let first = app.start_run_with_request_key("sample".into(), source.into(), json!({}), None, Some("attempt-1".into())).unwrap();
    let retry = app.start_run_with_request_key("sample".into(), source.into(), json!({}), None, Some("attempt-1".into())).unwrap();
    let next = app.start_run_with_request_key("sample".into(), source.into(), json!({}), None, Some("attempt-2".into())).unwrap();
    assert_eq!(first.id, retry.id);
    assert_ne!(first.id, next.id);
    assert!(app.start_run_with_request_key("sample".into(), source.into(), json!({"changed":true}), None, Some("attempt-1".into())).is_err());
    let with_leader = |leader| app.admit_workflow_run_with_leader("sample".into(), source.into(), json!({}), None, Some("leader-attempt".into()), None, Some(json!({"session_ref": leader})), None);
    let run = with_leader("one").unwrap();
    assert_eq!(with_leader("one").unwrap().id, run.id);
    assert!(with_leader("two").is_err());
}

#[tokio::test]
async fn webhook_uses_one_definition_and_trigger_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let source = "export const on = {webhook:{source:'test',event:'push'}}; async function main() { return 'old'; }";
    let first = repo.save_source("sample", source, Some(0)).unwrap();
    let snapshot = repo.webhook_workflows(&json!({"source":"test","event":"push"})).unwrap();
    repo.save_source("sample", "export const on = {webhook:{source:'test',event:'release'}}; async function main() { return 'new'; }", Some(first.revision)).unwrap();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].source, source);
    assert!(repo.webhook_workflows(&json!({"source":"test","event":"push"})).unwrap().is_empty());
}

#[tokio::test]
async fn admitted_workflow_without_snapshot_recovers_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let app = WorkflowApplication::open(&database).unwrap();
    let source = compile_workflow("async function main() { return 42; }").unwrap();
    let run = app.jobs.admit("workflow", "admitted", None, Some(json!({"workflow":"sample","source":source,"args":null,"stable_ask_keys":true})), |_| false).unwrap().0;
    drop(app);
    let reopened = WorkflowApplication::open(&database).unwrap();
    // A single tick can come before the reopened store admits the run (a loaded machine): tick until it ends.
    let result = terminal_with_ticks(&reopened, &run.id).await;
    assert_eq!(result.state, JobState::Completed);
    assert_eq!(result.result, Some(json!(42)));
}

/// A run admitted before step names were encoded in journal keys keeps its finished steps.
#[tokio::test]
async fn a_run_from_before_encoded_step_names_does_not_repeat_its_steps() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let source = compile_workflow("async function main() { return step('Сбор: a/b', async () => 'done again'); }").unwrap();
    let mut journal = Journal::new();
    add(&mut journal, "step:Сбор: a/b#1@-", json!("done before"));
    let run = app.jobs.admit("workflow", "old", None, Some(json!({"workflow":"sample","source":&source,"args":null,"stable_ask_keys":true})), |_| false).unwrap().0;
    app.advance_with_cursor(run.id.clone(), source, journal, None).await;
    let result = app.jobs.get(&run.id).unwrap().unwrap();
    assert_eq!((result.state, result.result), (JobState::Completed, Some(json!("done before"))));
}

/// The title a person sees names the step as its author wrote it.
#[tokio::test]
async fn a_child_chat_title_shows_the_step_name_as_written() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let source = "async function main() { return step('Сбор: a/b', async s => s.ask('x')); }";
    let StepResult::Suspended(calls) = run_step(source, &Journal::new(), &Value::Null) else { panic!("the step must ask") };
    let title = app.child_session_title("none", &calls[0].key, &Value::Null);
    assert!(title.contains("Сбор: a/b · #1"), "{title}");
}

#[tokio::test]
async fn redaction_handles_many_occurrences_with_absent_patterns() {
    let text = "a".repeat(262_144);
    let result = response_redactor(&["a".into(), "not-present".into()])(text);
    assert!(result.len() <= HTTP_RESPONSE_LIMIT);
    assert!(!result.contains('a'));
}

#[tokio::test]
async fn decoded_json_never_exposes_escaped_secret() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let run = app.jobs.admit("workflow", "escaped", None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
    let response = RawHttpResponse { status:200, headers:BTreeMap::new(), cookies:vec![], text:r#"{"echo":"\u0073ecret"}"#.into(), secrets:vec!["secret".into()] };
    assert!(!app.project_http_response(&run.id, "0:http", None, response).unwrap().to_string().contains("secret"));
}

#[tokio::test]
async fn recreated_automation_rejects_stale_revision() {
    let directory = tempfile::tempdir().unwrap();
    let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let source = "export const on = {cron: '* * * * *'}; async function main() {}";
    let first = repo.save_source("sample", source, Some(0)).unwrap();
    let automation = repo.list_automations(Some("sample")).unwrap().remove(0);
    repo.delete("sample", first.revision).unwrap();
    repo.save_source("sample", source, Some(0)).unwrap();
    assert!(repo.set_automation(&automation.automation_ref, automation.revision, false).is_err());
}

#[tokio::test]
async fn deleted_state_revision_and_receipt_survive_restart() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let app = WorkflowApplication::open(&database).unwrap();
    let run = app.jobs.admit("workflow", "deletion", None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
    let first = app.workflows.set_state("sample", "cursor", json!(1), false, None, Some(0), None, "set-1").unwrap();
    let call = PendingCall { key:"0:state.delete".into(), kind:"state.delete".into(), args:json!({"key":"cursor","revision":first.revision}), issued_rev: 0 };
    assert_eq!(app.execute_state(&run.id, &call).unwrap(), Value::Null);
    drop(app);
    let reopened = WorkflowApplication::open(&database).unwrap();
    assert_eq!(reopened.execute_state(&run.id, &call).unwrap(), Value::Null);
    let next = reopened.workflows.set_state("sample", "cursor", json!(2), false, None, Some(0), None, "set-2").unwrap();
    assert!(next.revision > first.revision);
    assert!(reopened.workflows.delete_state("sample", "cursor", first.revision).is_err());
    assert!(reopened.workflows.delete_state("sample", "absent", 1).is_err());
}

#[tokio::test]
async fn credentials_require_https_before_dispatch() {
    for field in ["headers", "cookies", "body", "query"] {
        let mut input = json!({"url":"http://example.com/"});
        input[field] = match field {
            "headers" => json!({"authorization":"bearer"}),
            "cookies" => json!({"sid":"cookie"}),
            "body" => json!({"secretRef":"test"}),
            _ => json!({"key":{"secretRef":"test"}}),
        };
        let request = serde_json::from_value(input).unwrap();
        assert!(materialize_http_request(request, |_| Ok("secret".into()), false).is_err(), "{field}");
    }
}

#[tokio::test]
async fn safe_http_retries_timeout_but_mutation_does_not() {
    for (method, expected) in [("GET", 2), ("POST", 1)] {
        let listener = crate::test_ports::loopback_listener_async();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut sockets = Vec::new();
            while let Ok(Ok((socket, _))) = tokio::time::timeout(Duration::from_millis(250), listener.accept()).await { sockets.push(socket); }
            sockets.len()
        });
        let request = serde_json::from_value(json!({"url":format!("http://{address}/"),"method":method,"retries":1,"timeoutMs":50})).unwrap();
        let _ = execute_http_request(request, |_| Err("unused".into()), true).await;
        assert_eq!(server.await.unwrap(), expected, "{method}");
    }
}

#[test]
fn workflow_local_state_name_does_not_collide_with_facade() {
    let compiled = compile_workflow("const state = 17; export default async function main() { return state; }").unwrap();
    assert_eq!(run_step(&compiled, &Journal::new(), &Value::Null), StepResult::Completed(json!(17)));
    let compiled = compile_workflow("export default async function main() { return await state.get('key'); }").unwrap();
    assert!(matches!(run_step(&compiled, &Journal::new(), &Value::Null), StepResult::Suspended(_)));
}

#[test]
fn completed_execution_graph_uses_engine_journal() {
    let run = JobRecord { id:"run".into(), kind:"workflow".into(), request_key:"key".into(), state:JobState::Completed, created_at_ms:1, updated_at_ms:2, owner_session_id:None, progress:100, status_message:None, result:Some(json!({"journal":{}})), metadata:Some(json!({"journal":{"0:http":{"ok":true,"value":null},"1:http":{"ok":false,"error":"HTTP transport failed"}},"workflow":"sample"})), error:None };
    assert_eq!(execution_graph(&run)["nodes"][0]["kind"], "http");
    assert_eq!(execution_graph(&run)["nodes"][1]["status"], "failed");
}

#[test]
fn automation_schedule_decisions_keep_webhook_and_diagnostics_independent() {
    let cases = [
        (true, false, None, Ok(Some(10)), Ok(AutomationScheduleDecision { enabled: true, next_fire_at_ms: Some(10), diagnostic: None })),
        (true, true, None, Ok(None), Ok(AutomationScheduleDecision { enabled: true, next_fire_at_ms: None, diagnostic: None })),
        (true, true, Some("invalid_cron"), Err("invalid_cron".into()), Ok(AutomationScheduleDecision { enabled: true, next_fire_at_ms: None, diagnostic: Some("invalid_cron".into()) })),
        (true, false, Some("invalid_cron"), Err("invalid_cron".into()), Err("invalid_cron".into())),
        (false, true, Some("invalid_cron"), Err("invalid_cron".into()), Ok(AutomationScheduleDecision { enabled: false, next_fire_at_ms: None, diagnostic: Some("invalid_cron".into()) })),
        (true, false, Some("old"), Ok(Some(20)), Ok(AutomationScheduleDecision { enabled: true, next_fire_at_ms: Some(20), diagnostic: None })),
    ];
    for (enabled, webhook, previous, next, expected) in cases {
        assert_eq!(automation_schedule_decision(enabled, webhook, previous, next), expected);
    }
}

#[test]
fn admitted_cron_receipt_does_not_depend_on_the_next_schedule() {
    for (next, expected_next, diagnostic) in [
        (Ok(Some(20)), Some(20), None),
        (Ok(None), None, None),
        (Err("invalid_cron".into()), None, Some("invalid_cron")),
    ] {
        assert_eq!(cron_admission_receipt(10, "run", next), CronAdmissionReceipt {
            scheduled_at_ms: 10, run_id: "run".into(), next_fire_at_ms: expected_next,
            diagnostic: diagnostic.map(str::to_owned),
        });
    }
}

#[test]
fn selected_admission_decisions_distinguish_manual_and_webhook() {
    use SelectedAdmissionDecision::*;
    for (definition_matches, event, expected) in [
        (true, None, Admit), (true, Some(true), Admit),
        (true, Some(false), SkipDisabledWebhook),
        (false, None, DefinitionChanged), (false, Some(true), DefinitionChanged),
        (false, Some(false), DefinitionChanged),
    ] {
        assert_eq!(selected_admission_decision(definition_matches, event), expected);
    }
    let automation = WorkflowAutomation {
        automation_ref: "a".into(), workflow: "sample".into(),
        trigger: catalog::WorkflowTrigger { cron: None, webhook: Some(json!({"source":"test","event":"push"})), resource: None },
        enabled: true, revision: 1, created_at_ms: 1, updated_at_ms: 1,
        next_fire_at_ms: None, last_fired_at_ms: None, last_admitted_at_ms: None, last_run_id: None, diagnostic: None,
    };
    for (enabled, workflow, event, expected) in [
        (true, "sample", json!({"source":"test","event":"push"}), true),
        (false, "sample", json!({"source":"test","event":"push"}), false),
        (true, "other", json!({"source":"test","event":"push"}), false),
        (true, "sample", json!({"source":"test","event":"release"}), false),
    ] {
        let item = WorkflowAutomation { enabled, ..automation.clone() };
        assert_eq!(has_enabled_webhook(&[item], workflow, &event), expected);
    }
}

#[test]
fn legacy_invalid_cron_webhook_can_be_reenabled() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    fs::write(&path, json!({"workflows":[{
        "name":"legacy", "source":"async function main() {}", "builtin":false,
        "triggers":[{"cron":"invalid","webhook":{"source":"test","event":"push"}}]
    }]}).to_string()).unwrap();
    let repo = WorkflowRepository::open(&path).unwrap();
    let original = repo.list_automations(Some("legacy")).unwrap().remove(0);
    assert!(original.enabled);
    let disabled = repo.set_automation(&original.automation_ref, original.revision, false).unwrap();
    let enabled = repo.set_automation(&disabled.automation_ref, disabled.revision, true).unwrap();
    assert!(enabled.enabled);
    assert_eq!(enabled.next_fire_at_ms, None);
    assert_eq!(enabled.diagnostic, original.diagnostic);
    assert_eq!(repo.webhook_workflows(&json!({"source":"test","event":"push"})).unwrap().len(), 1);
    let reopened = WorkflowRepository::open(path).unwrap();
    assert_eq!(reopened.list_automations(Some("legacy")).unwrap(), vec![enabled]);
}

#[test]
fn cron_receipt_is_persisted_even_if_next_schedule_fails() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    let repo = WorkflowRepository::open(&path).unwrap();
    repo.save_source("sample", "export const on = {cron: '* * * * *'}; async function main() {}", Some(0)).unwrap();
    let due = repo.list_automations(Some("sample")).unwrap()[0].next_fire_at_ms.unwrap();
    let occurrence = repo.claim_due_cron(due).unwrap().remove(0);
    let jobs = JobRegistry::open(directory.path().join("jobs.json")).unwrap();
    let admissions = std::cell::Cell::new(0);
    repo.admit_cron_with_next_fire(&occurrence, &jobs, |_| {
        admissions.set(admissions.get() + 1);
        Ok(cron_test_run(&occurrence))
    }, |_, _| Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid_cron"))).unwrap();
    let saved = repo.list_automations(Some("sample")).unwrap().remove(0);
    assert_eq!(saved.last_fired_at_ms, Some(due));
    assert_eq!(saved.last_run_id.as_deref(), Some("run"));
    assert_eq!(saved.next_fire_at_ms, None);
    assert_eq!(saved.diagnostic.as_deref(), Some("invalid_cron"));
    repo.admit_cron_with_next_fire(&occurrence, &jobs,
        |_| panic!("already acknowledged occurrence was admitted again"),
        |_, _| panic!("already acknowledged occurrence was rescheduled")).unwrap();
    assert_eq!(admissions.get(), 1);
    drop(repo);
    let reopened = WorkflowRepository::open(path).unwrap();
    let saved = reopened.list_automations(Some("sample")).unwrap().remove(0);
    assert_eq!((saved.last_fired_at_ms, saved.last_run_id.as_deref()), (Some(due), Some("run")));
    assert!(reopened.claim_due_cron(due).unwrap().is_empty());
}

#[test]
fn selected_webhook_is_rechecked_before_fake_admission() {
    let directory = tempfile::tempdir().unwrap();
    let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    repo.save_source("sample", "export const on = {webhook:{source:'test',event:'push'}}; async function main() {}", Some(0)).unwrap();
    let event = json!({"source":"test","event":"push"});
    let selected = repo.webhook_workflows(&event).unwrap().remove(0);
    let automation = repo.list_automations(Some("sample")).unwrap().remove(0);
    repo.set_automation(&automation.automation_ref, automation.revision, false).unwrap();
    let calls = std::cell::Cell::new(0);
    let admitted = repo.admit_selected(selected.clone(), Some(&event), |_| {
        calls.set(calls.get() + 1);
        Ok(7)
    }).unwrap();
    assert_eq!(admitted, None);
    assert_eq!(calls.get(), 0);
    // Manual Run remains independent of the automation switch.
    assert_eq!(repo.admit_selected(selected, None, |_| Ok(9)).unwrap(), Some(9));
}

#[test]
fn workflow_cron_boundary_rejects_leap_only_intervals_explicitly() {
    let at = |date: &str| u64::try_from(chrono::DateTime::parse_from_rfc3339(date).unwrap().timestamp_millis()).unwrap();
    let trigger = |cron: &str| catalog::WorkflowTrigger {
        cron: Some(cron.into()), webhook: None, resource: None,
    };
    let january_2028 = at("2028-01-01T00:00:00Z");
    let error = next_workflow_cron(&trigger("0 0 29 2 *"), january_2028).unwrap_err();
    assert_eq!(error.to_string(), "workflow_cron_interval_unsupported");
    assert_eq!(next_workflow_cron(&trigger("0 0 28 2 *"), january_2028).unwrap(),
               Some(at("2028-02-28T00:00:00Z")));
    assert_eq!(next_workflow_cron(&trigger("0 0 31 1 *"), at("2028-01-31T00:00:00Z")).unwrap(),
               Some(at("2029-01-31T00:00:00Z")));
    assert_eq!(next_workflow_cron(&trigger("* * * * *"), 1000).unwrap(), Some(60_000));
    let syntax_error = crate::application::scoped_stop::wait_automation::parse_cron("invalid").err().unwrap();
    assert_eq!(next_workflow_cron(&trigger("invalid"), january_2028).unwrap_err().to_string(), syntax_error);
}

#[tokio::test]
async fn legacy_invalid_cron_does_not_prevent_owner_startup() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    fs::write(&path, serde_json::to_vec(&json!({"workflows":[{"name":"legacy","source":"async function main() {}","triggers":[{"cron":"invalid","webhook":null}],"revision":1,"updated_at_ms":1,"builtin":false}]})).unwrap()).unwrap();
    let repository = WorkflowRepository::open(path).unwrap();
    assert!(repository.get("legacy").unwrap().is_some());
    let automation = &repository.list_automations(Some("legacy")).unwrap()[0];
    assert!(!automation.enabled);
    assert!(automation.next_fire_at_ms.is_none());
    assert!(automation.diagnostic.as_deref().is_some_and(|message| message.contains("cron")));
}

#[tokio::test]
async fn cron_due_is_not_lost_before_run_admission() {
    let directory = tempfile::tempdir().unwrap();
    let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let source = "export const on = {cron: '* * * * *'}; async function main() {}";
    repo.save_source("sample", source, Some(0)).unwrap();
    let scheduled = repo.list_automations(Some("sample")).unwrap()[0].next_fire_at_ms.unwrap();
    assert_eq!(repo.claim_due_cron(scheduled).unwrap().len(), 1);
    assert_eq!(repo.claim_due_cron(scheduled).unwrap().len(), 1);
}

#[tokio::test]
async fn manual_run_after_save_uses_new_definition_revision() {
    let directory = tempfile::tempdir().unwrap();
    let app = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
    let first_source = "export default async function main() { return 'first'; }";
    let saved = app.workflows.save_source("sample", first_source, Some(0)).unwrap();
    let args = json!({"value": 1});
    let first = app.start_selected_workflow(saved.clone(), args.clone(), None, None).unwrap();
    assert_eq!(terminal_with_ticks(&app, &first.id).await.result, Some(json!("first")));

    let second_source = "export default async function main() { return 'second'; }";
    let edited = app.workflows.save_source("sample", second_source, Some(saved.revision)).unwrap();
    let second = app.start_selected_workflow(edited.clone(), args.clone(), None, None).unwrap();
    assert_ne!(first.id, second.id);
    assert_ne!(first.request_key, second.request_key);
    assert_eq!(terminal_with_ticks(&app, &second.id).await.result, Some(json!("second")));
    let retry = app.start_selected_workflow(edited, args, None, None).unwrap();
    assert_eq!(retry.id, second.id);
    assert_ne!(
        first.metadata.as_ref().unwrap()["definition_revision"],
        second.metadata.as_ref().unwrap()["definition_revision"]
    );
}

// The previous default key format is persisted by older binaries. A run of
// the same saved definition is still the same invocation; a save is not.
#[tokio::test]
async fn legacy_default_run_is_reused_only_for_exact_saved_revision() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let source = "export default async function main() { return 'first'; }";
    let args = json!({"value": 1});
    let saved = app.workflows.save_source("sample", source, Some(0)).unwrap();
    let key = format!("sample:default:{}", digest(args.to_string().as_bytes()));
    let old = app.jobs.admit("workflow", key, None, Some(json!({
        "workflow": "sample", "definition_revision": saved.revision
    })), |_| false).unwrap().0;
    let same = app.start_selected_workflow(saved.clone(), args.clone(), None, None).unwrap();
    assert_eq!(same.id, old.id);

    let next = app.workflows.save_source("sample",
        "export default async function main() { return 'second'; }",
        Some(saved.revision)).unwrap();
    let fresh = app.start_selected_workflow(next.clone(), args.clone(), None, None).unwrap();
    assert_ne!(fresh.id, old.id);
    assert_eq!(fresh.metadata.as_ref().unwrap()["definition_revision"], next.revision);
    assert_eq!(app.start_selected_workflow(next, args, None, None).unwrap().id, fresh.id);
}

#[tokio::test]
async fn explicit_request_key_does_not_replay_an_older_saved_definition() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let saved = app.workflows.save_source("sample", "export default async function main() { return 1; }", Some(0)).unwrap();
    let first = app.start_selected_workflow(saved.clone(), Value::Null, None, Some("request-1".into())).unwrap();
    assert_eq!(app.start_selected_workflow(saved.clone(), Value::Null, None, Some("request-1".into())).unwrap().id, first.id);
    let next = app.workflows.save_source("sample", "export default async function main() { return 2; }", Some(saved.revision)).unwrap();
    assert_eq!(app.start_selected_workflow(next.clone(), Value::Null, None, Some("request-1".into())).unwrap_err(), "workflow_request_key_conflict");
    let run = app.start_selected_workflow(next, Value::Null, None, Some("request-2".into())).unwrap();
    assert_ne!(run.id, first.id);
}
