use super::*;

#[tokio::test]
async fn workflow_artifacts_are_listed_read_and_spilled_when_large() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "artifact-test", None)
        .unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Running;
            job.result = Some(json!({}));
        })
        .unwrap();
    let small = PendingCall {
        key: "0:artifact".into(),
        kind: "artifact".into(),
        args: json!({"id":"summary","content":"# Ready","options":{"title":"Summary","kind":"markdown","primary":true}}),
        issued_rev: 0,
    };
    application.store_artifact(&job.id, &small).unwrap();
    let large_content = "x".repeat(WorkflowApplication::INLINE_ARTIFACT_BYTES + 1);
    let large = PendingCall {
        key: "1:artifact".into(),
        kind: "artifact".into(),
        args: json!({"id":"details","content":large_content,"options":{"title":"Details","description":"full","kind":"markdown"}}),
        issued_rev: 0,
    };
    let descriptor = application.store_artifact(&job.id, &large).unwrap();
    assert!(
        descriptor["path"]
            .as_str()
            .is_some_and(|path| Path::new(path).is_file())
    );

    let status = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Status {
                instance_ref: None,
                run_id: job.id.clone(),
            }),
        )
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(status["run"]["artifacts"].as_array().unwrap().len(), 2);
    let old_path = descriptor["path"].as_str().unwrap().to_owned();
    let replacement = PendingCall {
        args: json!({"id":"details","content":"y".repeat(WorkflowApplication::INLINE_ARTIFACT_BYTES + 2),"options":{"title":"New details","kind":"markdown"}}),
        ..large.clone()
    };
    let replacement = application.store_artifact(&job.id, &replacement).unwrap();
    assert_ne!(replacement["path"], descriptor["path"]);
    assert!(!Path::new(&old_path).exists());
    let fetched = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Artifact {
                instance_ref: None,
                run_id: job.id,
                id: "details".into(),
            }),
        )
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(
        fetched["artifact"]["content"].as_str().unwrap().len(),
        WorkflowApplication::INLINE_ARTIFACT_BYTES + 2
    );
}

#[test]
fn cancelled_workflow_rejects_and_removes_a_spilled_artifact() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "cancelled-artifact", None)
        .unwrap();
    application
        .jobs
        .update(&job.id, |job| job.state = JobState::Cancelled)
        .unwrap();
    let call = PendingCall {
        key: "0:artifact".into(),
        kind: "artifact".into(),
        args: json!({"id":"orphan","content":"x".repeat(WorkflowApplication::INLINE_ARTIFACT_BYTES + 1),"options":{"title":"Orphan","kind":"markdown"}}),
        issued_rev: 0,
    };
    assert!(application.store_artifact(&job.id, &call).is_err());
    let run_directory = application.run_directory.join(&job.id);
    assert!(fs::read_dir(run_directory).unwrap().next().is_none());
}

#[test]
fn workflow_artifact_rejects_forged_result_and_outside_spill_paths() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "forged-artifact", None)
        .unwrap();
    let outside = directory.path().join("outside.md");
    fs::write(&outside, "secret").unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.result = Some(json!({"artifacts":{"forged":{"path":outside}}}));
        })
        .unwrap();
    assert_eq!(
        application.artifact_content(&job.id, "forged"),
        Err("workflow_artifact_not_found")
    );
    application
        .jobs
        .update(&job.id, |job| {
            job.metadata = Some(json!({"artifacts":{"forged":{"path":outside}}}));
        })
        .unwrap();
    assert_eq!(
        application.artifact_content(&job.id, "forged"),
        Err("workflow_artifact_unavailable")
    );
}

#[tokio::test]
async fn workflow_snapshot_keeps_status_artifacts_metadata_authoritative() {
    for with_metadata in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .jobs
            .start("workflow", "artifact-metadata-test", None)
            .unwrap();
        application
            .jobs
            .update(&job.id, |job| job.state = JobState::Running)
            .unwrap();

        let canonical = if with_metadata {
            Some(
                application
                    .store_artifact(
                        &job.id,
                        &PendingCall {
                            key: "0:artifact".into(),
                            kind: "artifact".into(),
                            args: json!({"id":"summary","content":"canonical fixture",
                                "options":{"title":"Canonical","kind":"markdown","primary":true}}),
                            issued_rev: 0,
                        },
                    )
                    .unwrap(),
            )
        } else {
            None
        };
        // Workflow output can have an ordinary field named artifacts. It
        // does not become an engine-created artifact by being snapshotted.
        application
            .jobs
            .update(&job.id, |job| {
                job.result = Some(json!({"artifacts":{
                    "summary":{"id":"summary","title":"Result title","bytes":12,"primary":false},
                    "extra":{"id":"extra","title":"Result only","bytes":2,"primary":false}
                }}));
            })
            .unwrap();

        let (result, metadata) = application.snapshot(
            &job.id, "", &Journal::new(), &[], &Value::Null, Some((&[], None)), None,
        );
        // Persist only the synthetic snapshots, without advancing any workflow.
        application
            .jobs
            .update(&job.id, |job| {
                job.result = Some(result.clone());
                job.metadata = Some(metadata.clone());
            })
            .unwrap();
        let status = application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::Status {
                    instance_ref: None,
                    run_id: job.id.clone(),
                }),
            )
            .await
            .unwrap()
            .structured_content
            .unwrap();
        let expected = canonical.as_ref().map_or_else(
            || json!([]),
            |artifact| json!([{"id":artifact["id"],"title":artifact["title"],
                "bytes":artifact["bytes"],"primary":artifact["primary"]}]),
        );
        assert_eq!(status["run"]["artifacts"], expected);
        assert!(application.artifact_content(&job.id, "extra").is_err());
        if with_metadata {
            let artifact = application.artifact_content(&job.id, "summary").unwrap();
            assert_eq!(artifact["artifact"]["content"], "canonical fixture");
        } else {
            assert!(application.artifact_content(&job.id, "summary").is_err());
        }
    }
}

#[test]
fn replays_three_sequential_calls_and_parallel_calls() {
    let source = r#"async function main() {
            const a = await now();
            const b = await mcp("target", "one", {});
            const c = await sleep(10);
            const [d, e] = await Promise.all([mcp("target", "two", {}), mcp("target", "three", {})]);
            return [a, b, c, d, e];
        }"#;
    let mut journal = Journal::new();
    assert_eq!(
        run_step(source, &journal, &Value::Null),
        StepResult::Suspended(vec![PendingCall {
            key: "0:now".into(),
            kind: "now".into(),
            args: json!({}),
            issued_rev: 0,
        },])
    );
    add(&mut journal, "0:now", json!(1));
    assert_eq!(
        run_step(source, &journal, &Value::Null),
        StepResult::Suspended(vec![PendingCall {
            key: "1:mcp".into(),
            kind: "mcp".into(),
            args: json!({"target":"target","tool":"one","args":{}}),
            issued_rev: 0,
        },])
    );
    add(&mut journal, "1:mcp", json!(2));
    assert_eq!(
        run_step(source, &journal, &Value::Null),
        StepResult::Suspended(vec![PendingCall {
            key: "2:sleep".into(),
            kind: "sleep".into(),
            args: json!({"value":10}),
            issued_rev: 0,
        },])
    );
    add(&mut journal, "2:sleep", Value::Null);
    assert_eq!(
        run_step(source, &journal, &Value::Null),
        StepResult::Suspended(vec![
            PendingCall {
                key: "3:mcp".into(),
                kind: "mcp".into(),
                args: json!({"target":"target","tool":"two","args":{}}),
                issued_rev: 0,
            },
            PendingCall {
                key: "4:mcp".into(),
                kind: "mcp".into(),
                args: json!({"target":"target","tool":"three","args":{}}),
                issued_rev: 0,
            },
        ])
    );
    add(&mut journal, "3:mcp", json!(4));
    add(&mut journal, "4:mcp", json!(5));
    assert_eq!(
        run_step(source, &journal, &Value::Null),
        StepResult::Completed(json!([1, 2, null, 4, 5]))
    );
}

#[test]
fn question_and_leader_parsing_is_tolerant_and_typed() {
    let question = parse_question(
        "Hmm, I am stuck.\n```json\n{\"question\":\"red or blue?\",\"options\":[\"red\",\"blue\"]}\n```",
    )
    .unwrap();
    assert_eq!(question.question, "red or blue?");
    assert_eq!(question.options, vec!["red", "blue"]);
    assert_eq!(
        parse_question("{\"question\":\"go?\"}").unwrap().options,
        Vec::<String>::new()
    );
    // Not a question: no question field, empty question, or no JSON.
    assert_eq!(parse_question("{\"answer\":\"red\"}"), None);
    assert_eq!(parse_question("{\"question\":\"  \"}"), None);
    assert_eq!(parse_question("plain prose without braces"), None);
    assert_eq!(parse_question("{"), None);
    let reply = parse_leader_answer("Noise around {\"answer\":\"blue\"} the verdict.").unwrap();
    assert_eq!(reply, LeaderAnswer::Reply("blue".into()));
    assert_eq!(
        parse_leader_answer("{\"escalate\":\"need a human\"}").unwrap(),
        LeaderAnswer::Escalate("need a human".into())
    );
    assert_eq!(parse_leader_answer("{\"answer\":42}"), None);
    assert_eq!(parse_leader_answer("no json"), None);
}

#[test]
fn leader_is_declared_by_run_arg_or_source_export() {
    assert_eq!(
        leader_from_run(Some(&json!({"session_ref": "lead"})), "")
            .unwrap()
            .unwrap()["session_ref"],
        json!("lead")
    );
    let from_source = leader_from_run(
        None,
        "export const leader = { prompt: 'decide', model: 'gpt-6.1-terra' };\nexport default async function main() {}",
    )
    .unwrap()
    .unwrap();
    assert_eq!(from_source["prompt"], json!("decide"));
    assert!(
        leader_from_run(None, "export default async function main() {}")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        leader_from_run(Some(&json!("not-an-object")), ""),
        Err("workflow_leader_invalid")
    );
    assert_eq!(
        leader_from_run(Some(&json!({"model": "m"})), ""),
        Err("workflow_leader_invalid")
    );
    // The shared source-object reader keeps the trigger contract.
    assert!(
        workflow_triggers_from_source("export const on = { resource: { target: 'x' } };")
            .is_none()
    );
}

#[test]
fn resource_source_contract_is_exposed_without_enabling_it() {
    let source = "export const on = { resource: { target: 'bezbrowser', uri: 'bezbrowser://chat/inbox/browser' } }; export default async function main() { return await wait({ kind: 'mcpResource', target: 'bezbrowser', uri: 'bezbrowser://chat/inbox/browser' }); }";
    let trigger = workflow_triggers_from_source(source).unwrap();
    assert_eq!(
        serde_json::to_value(&trigger[0]).unwrap()["resource"]["target"],
        "bezbrowser"
    );
    assert_eq!(
        serde_json::to_value(&trigger[0]).unwrap()["resource"]["uri"],
        "bezbrowser://chat/inbox/browser"
    );
    assert!(
        workflow_triggers_from_source("export const on = { resource: { target: 'x' } };")
            .is_none()
    );
    validate_source(source).unwrap();
    assert!(validate_source("export default async function main() { const request: WorkflowResourceWait = { kind: 'mcpResource', target: 1, uri: 'x' }; return wait(request); }").is_err());
    let dir = tempfile::tempdir().unwrap();
    let blocks = BlockRepository::open(dir.path().join("blocks.json"))
        .unwrap()
        .list()
        .unwrap();
    for name in ["resource.wait", "bezbrowser.waitInbox"] {
        let block = blocks.iter().find(|block| block.name == name).unwrap();
        validate_fragment(&block_declaration(&block.signature).unwrap(), &block.source)
            .unwrap();
    }
    let generic = blocks
        .iter()
        .find(|block| block.name == "resource.wait")
        .unwrap();
    assert!(generic.source.contains("mcpResource"));
    let schema = schemars::schema_for!(catalog::WorkflowTrigger);
    let schema = serde_json::to_value(schema).unwrap();
    assert!(schema.to_string().contains("WorkflowResourceTrigger"));
}

#[test]
fn extracts_exported_webhook_trigger_metadata() {
    let source = r#"
            export const on = {
                webhook: {
                    source: "github",
                    event: "check_suite",
                    match: { conclusion: "failure" }
                }
            };
            export default async function main() { return await now(); }
        "#;
    assert_eq!(
        workflow_triggers_from_source(source),
        Some(vec![catalog::WorkflowTrigger {
            webhook: Some(json!({
                "source": "github",
                "event": "check_suite",
                "match": {"conclusion": "failure"}
            })),
            cron: None,
            resource: None,
        }])
    );
}

#[test]
fn definition_crud_keeps_exact_revisions_and_separate_automations() {
    let directory = tempfile::tempdir().unwrap();
    let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let first_source = "export const on = { webhook: { source: 'github', event: 'push' } };\nexport default async function main() { return '  exact  '; }\n";
    let first = repository
        .save_source("release", first_source, None)
        .unwrap();
    assert_eq!(first.source, first_source);
    assert_eq!(first.revision, 1);
    let automation = repository
        .list_automations(Some("release"))
        .unwrap()
        .remove(0);
    assert!(automation.enabled);
    assert_eq!(automation.workflow, "release");

    repository
        .set_automation(&automation.automation_ref, automation.revision, false)
        .unwrap();
    let second_source = "export default async function main() { return 'changed'; }\n";
    let second = repository
        .save_source("release", second_source, Some(first.revision))
        .unwrap();
    assert_eq!(second.revision, 2);
    assert_eq!(repository.revisions("release").unwrap().len(), 2);
    assert_eq!(
        repository
            .save_source("release", second_source, Some(second.revision))
            .unwrap()
            .revision,
        second.revision
    );
    assert_eq!(repository.revisions("release").unwrap().len(), 2);
    assert!(
        repository
            .list_automations(Some("release"))
            .unwrap()
            .is_empty()
    );
    assert!(repository.save_source("release", "bad", Some(1)).is_err());

    repository.delete("release", second.revision).unwrap();
    assert!(repository.get("release").unwrap().is_none());
    assert_eq!(
        repository.revisions("release").unwrap()[0].source,
        first_source
    );
}

#[test]
fn a_workflow_that_ships_switched_off_waits_for_the_page() {
    let directory = tempfile::tempdir().unwrap();
    let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let source = "export const on = { cron: '0 7 * * 0', enabled: false };\nexport default async function main() { return 'ok'; }";
    let saved = repository.save_source("weekly", source, None).unwrap();
    let automation = repository.list_automations(Some("weekly")).unwrap().remove(0);
    assert!(!automation.enabled);
    assert_eq!(automation.next_fire_at_ms, None);
    // The page switches it on; the next text of the same workflow leaves that choice alone.
    repository.set_automation(&automation.automation_ref, automation.revision, true).unwrap();
    repository.save_source("weekly", &format!("{source}\n// next text"), Some(saved.revision)).unwrap();
    let again = repository.list_automations(Some("weekly")).unwrap().remove(0);
    assert!(again.enabled);
    assert!(again.next_fire_at_ms.is_some());
    // Without the mark a new schedule starts switched on, as before.
    repository
        .save_source("hourly", "export const on = { cron: '0 * * * *' };\nexport default async function main() { return 'ok'; }", None)
        .unwrap();
    assert!(repository.list_automations(Some("hourly")).unwrap()[0].enabled);
}

#[test]
fn cron_automation_claim_survives_restart_and_fires_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    let repository = WorkflowRepository::open(&path).unwrap();
    repository
        .save_source(
            "scheduled",
            "export const on = { cron: '* * * * *' };\nexport default async function main() { return 'ok'; }",
            None,
        )
        .unwrap();
    let automation = repository
        .list_automations(Some("scheduled"))
        .unwrap()
        .remove(0);
    let due = automation.next_fire_at_ms.unwrap();
    drop(repository);

    let reopened = WorkflowRepository::open(path).unwrap();
    let claimed = reopened.claim_due_cron(due).unwrap();
    assert_eq!(claimed.len(), 1);
    let occurrence = &claimed[0];
    assert_eq!(occurrence.automation_ref, automation.automation_ref);
    assert_eq!(occurrence.scheduled_at_ms, due);
    let jobs = JobRegistry::open(directory.path().join("jobs.json")).unwrap();
    reopened.admit_cron(occurrence, &jobs, |_| Some(cron_test_run(occurrence))).unwrap();
    assert!(reopened.claim_due_cron(due).unwrap().is_empty());
}

#[test]
fn legacy_typescript_array_migrates_and_probe_leaves_store_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("owner.workflows.json");
    let legacy = br#"[{"name":"demo","source":"export default async function main() {}","updatedAt":"2026-12-10T00:00:00.000Z"}]"#;
    fs::write(&path, legacy).unwrap();
    WorkflowRepository::check_store(&path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), legacy);
    assert!(!path.with_extension("workflows.lock").exists());

    let repository = WorkflowRepository::open(&path).unwrap();
    let definition = repository.get("demo").unwrap().unwrap();
    assert_eq!(definition.updated_at_ms, 1796860800000);
    let migrated = fs::read(&path).unwrap();
    assert!(serde_json::from_slice::<Vec<serde_json::Value>>(&migrated).is_err());
    WorkflowRepository::check_store(&path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), migrated);
}

#[test]
fn upgraded_store_refuses_legacy_rust_writers() {
    #[derive(Deserialize)]
    struct LegacyFile {
        #[serde(default)]
        workflows: Vec<WorkflowDefinition>,
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("owner.workflows.json");
    fs::write(&path, br#"{"workflows":[],"state_revisions":{"demo":3}}"#).unwrap();
    let repository = WorkflowRepository::open(&path).unwrap();
    let legacy = serde_json::from_slice::<LegacyFile>(&fs::read(&path).unwrap());
    assert!(legacy.map(|file| file.workflows).is_err());
    assert_eq!(repository.read().unwrap().state_revisions.get("demo"), Some(&3));
}

#[cfg(unix)]
#[test]
fn workflow_store_and_lock_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("owner.workflows.json");
    let lock = path.with_extension("workflows.lock");
    fs::write(&path, br#"{"workflows":[]}"#).unwrap();
    fs::write(&lock, []).unwrap();
    for file in [&path, &lock] {
        fs::set_permissions(file, fs::Permissions::from_mode(0o666)).unwrap();
    }
    let repository = WorkflowRepository::open(&path).unwrap();
    repository.save_source("demo", "export default async function main() {}", None).unwrap();
    for file in [&path, &lock] {
        assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn reordering_triggers_preserves_the_disabled_schedule() {
    let directory = tempfile::tempdir().unwrap();
    let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let source = "export default async function main() { return 1; }";
    let triggers = |first, second| serde_json::from_value(json!([{"cron":first}, {"cron":second}])).unwrap();
    let first = repo.save_source_with_triggers("sample", source, None, Some(triggers("1 * * * *", "2 * * * *")), None).unwrap();
    let old = repo.list_automations(Some("sample")).unwrap().into_iter().find(|row| row.trigger.cron.as_deref() == Some("1 * * * *")).unwrap();
    repo.set_automation(&old.automation_ref, old.revision, false).unwrap();
    repo.save_source_with_triggers("sample", source, Some(first.revision), Some(triggers("2 * * * *", "1 * * * *")), None).unwrap();
    let rows = repo.list_automations(Some("sample")).unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row.enabled, row.trigger.cron.as_deref() == Some("2 * * * *"));
    }
}
