    #[tokio::test]
    async fn cron_restart_recovers_admission_before_ack_after_definition_edit() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&database).unwrap();
        let source = "export const on = {cron: '* * * * *'}; async function main() { return 42; }";
        let definition = app.workflows.save_source("sample", source, Some(0)).unwrap();
        let due = unix_ms();
        let mut file = app.workflows.read_to_change().unwrap();
        file.automations[0].next_fire_at_ms = Some(due);
        app.workflows.write(&file).unwrap();
        let occurrence = app.workflows.claim_due_cron(due, |_| true).unwrap().remove(0);
        app.workflows.admit_cron(&occurrence, &app.jobs, |_| Err("workflow_compile_failed: compiler unavailable".into())).unwrap();
        drop(app);
        let app = WorkflowApplication::open(&database).unwrap();
        assert_eq!(app.workflows.claim_due_cron(due, |_| true).unwrap().len(), 1);
        let automation = app.workflows.list_automations(Some("sample")).unwrap().remove(0);
        assert_eq!(automation.diagnostic.as_deref(), Some("workflow_compile_failed: compiler unavailable"));
        assert_eq!(automation.next_fire_at_ms, Some(due));
        assert_eq!(automation.last_admitted_at_ms, None);
        let observer = CronWatch::open(&database.with_extension("workflows.json"));
        assert_eq!(observer.health_at(due + 299_999).unwrap(), CronHealth::BeforeDeadline { deadline_ms: due + 300_000 });
        assert_eq!(observer.health_at(due + 300_000).unwrap(), CronHealth::Stalled { since_ms: due });
        assert!(app.jobs.list().unwrap().is_empty());

        // Persist only the job, as if the process exited before spawn and cron acknowledgement.
        let event = occurrence.event();
        let request_key = format!("sample:{}", digest(event.to_string().as_bytes()));
        let run = app.jobs.admit("workflow", request_key, None, Some(json!({
            "workflow": "sample", "args": event, "source": compile_workflow(source).unwrap(),
            "definition_revision": definition.revision,
            "cron_automation_revision": occurrence.automation_revision,
        })), |_| false).unwrap().0;
        app.record(&run.id, JobState::Completed, None, Some(json!(42)), json!({"args": event}));
        drop(app);

        let reopened = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
        reopened.workflows.save_source("sample", &source.replace("42", "99"), Some(definition.revision)).unwrap();
        let refused = reopened.workflows.list_automations(Some("sample")).unwrap().remove(0);
        assert!(refused.diagnostic.is_some());
        reopened.tick_cron_automations_at(due);
        reopened.tick_cron_automations_at(due);
        let automation = reopened.workflows.list_automations(Some("sample")).unwrap().remove(0);
        assert_eq!(automation.last_fired_at_ms, Some(due));
        assert_eq!(automation.last_admitted_at_ms, Some(run.created_at_ms));
        assert_eq!(automation.diagnostic, None);
        assert_eq!(automation.last_run_id.as_deref(), Some(run.id.as_str()));
        assert_eq!(reopened.jobs.list().unwrap().len(), 1);
        assert_eq!(terminal(&reopened, &run.id).await.result, Some(json!(42)));
        let manual = reopened.admit_workflow_run("sample".into(), source.into(), event, None, None, None).unwrap();
        assert_ne!(manual.id, run.id);
        assert_eq!(terminal(&reopened, &manual.id).await.result, Some(json!(42)));
    }

