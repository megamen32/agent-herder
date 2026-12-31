    #[test]
    fn run_view_excludes_internal_replay_and_unknown_fields() {
        let job = JobRecord {
            id: "run".into(),
            kind: "workflow".into(),
            request_key: "key".into(),
            state: JobState::Waiting,
            created_at_ms: 1,
            updated_at_ms: 2,
            owner_session_id: None,
            progress: 10,
            status_message: None,
            error: None,
            result: Some(
                json!({"source":"code", "journal":{"0:mcp":{"value":"secret-result"}}, "pending":[], "future_private":"secret-future"}),
            ),
            metadata: Some(
                json!({"workflow":"example", "source":"code", "journal":{"0:mcp":{"value":"secret-metadata"}}, "events":[], "future_private":"secret-future"}),
            ),
        };
        let original = job.clone();
        let view = run_view(&job);
        let text = view.to_string();
        assert!(!text.contains("secret-"), "{text}");
        assert!(view["result"].get("journal").is_none());
        assert!(view["metadata"].get("journal").is_none());
        assert_eq!(view["metadata"]["workflow"], "example");
        assert_eq!(view["result"]["pending"], json!([]));
        assert_eq!(job, original);

        for (result, expected) in [
            (json!({"source": "registry", "count": 1}), json!({"source": "registry", "count": 1})),
            (json!({"source": {"kind": "catalog"}, "answer": 42}), json!({"source": {"kind": "catalog"}, "answer": 42})),
            (json!({"source": "registry", "token": "private-token"}), json!({"source": "registry", "token": "[REDACTED]"})),
        ] {
            let completed = JobRecord {
                state: JobState::Completed,
                result: Some(result.clone()),
                ..job.clone()
            };
            let view = run_view(&completed);
            assert_eq!(view["result"], expected);
            assert!(view["metadata"].get("source").is_none());
            assert!(view["metadata"].get("journal").is_none());
            assert_eq!(completed.result, Some(result));
        }
    }

    #[test]
    fn run_view_lists_only_current_human_questions_without_dispatch_receipts() {
        let mut job=review3_record();
        job.result=Some(json!({"pending":[{"key":"a"},{"key":"b"},{"key":"c"}],
            "dispatch":{
                "a":{"question":{"id":"q1","state":"human","text":"Which?","options":["A"],"form":{"id":"secret-form"}},"delivery_key":"secret-delivery"},
                "b":{"question":{"id":"q2","state":"leader","text":"not for the owner"}},
                "c":{"question":{"id":"q3","state":"human","text":"already answered"}},
                "stale":{"question":{"id":"q4","state":"human","text":"stale"}}},
            "journal":{"c":{"receipt":"private"}}}));
        let view=run_view(&job);
        assert_eq!(view["human_questions"],json!([{"question_id":"q1","question":"Which?","options":["A"],"native_form":true}]));
        assert!(!view.to_string().contains("secret-"));
        job.state=JobState::Completed;
        job.result=None;
        assert_eq!(run_view(&job)["human_questions"],json!([]));
    }

    fn review3_record() -> JobRecord {
        JobRecord {
            id: "synthetic-run".into(), kind: "workflow".into(), request_key: "synthetic-key".into(),
            state: JobState::Waiting, created_at_ms: 1, updated_at_ms: 2,
            owner_session_id: None, progress: 0, status_message: None,
            result: None, metadata: None, error: None,
        }
    }

    #[test]
    fn review3_explicit_state_key_requires_fingerprinted_receipt() {
        let mut file = WorkflowFile::default();
        let (first, _) = WorkflowRepository::apply_state_write(&mut file, "sample", "cursor",
            json!(1), false, None, Some(0), None, "api:synthetic-implicit", None, false).unwrap();
        let unchanged = file.clone();
        let conflict = WorkflowRepository::apply_state_write(&mut file, "sample", "cursor",
            json!(2), false, None, Some(0), None, "api:synthetic-implicit", None, true);
        assert_eq!(conflict.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(file, unchanged);
        let (second, changed) = WorkflowRepository::apply_state_write(&mut file, "sample", "cursor",
            json!(2), false, None, Some(first.revision), None, "api:synthetic-implicit", None, true).unwrap();
        assert!(changed);
        assert_eq!(second.revision, first.revision + 1);
        let (replay, changed) = WorkflowRepository::apply_state_write(&mut file, "sample", "cursor",
            json!(2), false, None, Some(first.revision), None, "api:synthetic-implicit", None, true).unwrap();
        assert_eq!(replay, second);
        assert!(!changed);
        assert!(WorkflowRepository::apply_state_write(&mut file, "sample", "cursor",
            json!(3), false, None, Some(first.revision), None, "api:synthetic-implicit", None, true).is_err());
    }

    #[tokio::test]
    async fn review3_default_run_dedup_respects_definition_lifetime() {
        for legacy in [None, Some(false), Some(true)] {
            let directory = tempfile::tempdir().unwrap();
            let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
            let source = "async function main() { return 1; }";
            let first = app.workflows.save_source("sample", source, Some(0)).unwrap();
            let args = json!("{\"answer\":42}");
            let old = if let Some(normalized) = legacy {
                let key_args = if normalized { normalize_workflow_args(args.clone()) } else { args.clone() };
                let key = format!("sample:{}", digest(key_args.to_string().as_bytes()));
                let old = app.jobs.admit("workflow", key, None, Some(json!({
                    "workflow":"sample", "definition_revision":first.revision,
                    "source":compile_workflow(source).unwrap(), "args":normalize_workflow_args(args.clone())
                })), |_| false).unwrap().0;
                app.jobs.update(&old.id, |job| job.state = JobState::Completed).unwrap();
                old
            } else {
                let old = app.start_run("sample".into(), source.into(), args.clone()).unwrap();
                assert_eq!(terminal(&app, &old.id).await.result, Some(json!(1)));
                old
            };
            app.workflows.delete("sample", first.revision).unwrap();
            let replacement = "async function main() { return 2; }";
            app.workflows.save_source("sample", replacement, Some(0)).unwrap();
            let new = app.start_run("sample".into(), replacement.into(), args.clone()).unwrap();
            assert_ne!(new.id, old.id, "legacy={legacy:?}");
            assert_eq!(terminal(&app, &new.id).await.result, Some(json!(2)));
            assert_eq!(app.start_run("sample".into(), replacement.into(), args).unwrap().id, new.id);
        }
    }

    #[tokio::test]
    async fn review3_unhosted_cron_tick_preserves_occurrence() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        app.workflows.save_source("scheduled",
            "export const on = {cron: '* * * * *'}; async function main() { return 42; }", Some(0)).unwrap();
        let mut file = app.workflows.read_to_change().unwrap();
        file.automations[0].next_fire_at_ms = Some(unix_ms());
        app.workflows.write(&file).unwrap();
        let before = app.workflows.list_automations(Some("scheduled")).unwrap();
        let existing = app.jobs.admit("workflow", "existing-owned", None, Some(json!({
            "workflow":"owned", "source":compile_workflow("async function main() { return 41; }").unwrap()
        })), |_| false).unwrap().0;
        app.tick();
        assert_eq!(app.workflows.list_automations(Some("scheduled")).unwrap(), before);
        assert_eq!(app.jobs.list().unwrap().len(), 1);
        assert_eq!(terminal(&app, &existing.id).await.result, Some(json!(41)));
        let eligible = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
        eligible.tick_cron_automations();
        let row = eligible.workflows.list_automations(Some("scheduled")).unwrap().remove(0);
        assert!(row.last_run_id.is_some());
        assert_eq!(terminal(&eligible, row.last_run_id.as_ref().unwrap()).await.result, Some(json!(42)));
    }

    #[tokio::test]
    async fn review3_local_intent_survives_directory_sync_failure() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let (run, compiled) = immediate_fixture(&app, "publication-proof",
            "async function main() { await browser('fixture','effect',{}); }");
        let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else { panic!("expected call") };
        let (snapshot, _) = app.snapshot(&run.id, &compiled, &Journal::new(), &[], &Value::Null,
            Some((&pending, None)), None);
        app.jobs.fail_next_directory_sync();
        let admitted = tokio::time::timeout(Duration::from_secs(3),
            app.claim_immediate_effect(&run.id, &pending[0].key, &snapshot)).await.unwrap();
        let ImmediateStart::Claimed(claim) = admitted else { panic!("same invocation must confirm its own never-sent intent") };
        assert!(app.jobs.last_failed_publication(&run.id).is_some());
        assert_eq!(app.jobs.get(&run.id).unwrap().unwrap().state, JobState::Running);
        assert_eq!(app.inflight.lock().unwrap().len(), 1);
        drop(claim);
        // A later invocation has no pre-dispatch proof and must remain closed.
        assert!(matches!(app.claim_immediate_effect(&run.id, &pending[0].key, &snapshot).await,
            ImmediateStart::Reconcile));
    }

    #[tokio::test]
    async fn review3_resume_rejects_recovered_immediate_intent() {
        for kind in ["http", "browser"] {
        for source_mode in [catalog::WorkflowResumeSource::Same, catalog::WorkflowResumeSource::Latest] {
            let directory = tempfile::tempdir().unwrap();
            let mut app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
            let expression = if kind == "http" { "http({url:'https://example.invalid'})" } else { "browser('fixture','effect',{})" };
            let source = format!("async function main() {{ await {expression}; }}");
            let (run, compiled) = immediate_fixture(&app, "recovered-intent", &source);
            let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else { panic!("expected call") };
            let key = pending[0].key.clone();
            app.jobs.update(&run.id, |job| {
                job.metadata.as_mut().unwrap()["workflow_name"] = json!("sample");
                job.result = Some(json!({"source":compiled,"journal":{},"pending":pending,
                    "dispatch":{key.clone():{"immediate_intent":true}}}));
            }).unwrap();
            // This synthetic fixture never dispatches an external request.
            app.immediate_test_effect = Some(Arc::new(|| panic!("unconfirmed effect was dispatched")));
            app.advance(run.id.clone(), compiled, Journal::new()).await;
            assert_eq!(app.jobs.get(&run.id).unwrap().unwrap().state, JobState::Failed);
            app.workflows.save_source("sample",
                &format!("async function main() {{ await now(); await {expression}; }}"), Some(0)).unwrap();
            assert_eq!(app.resume_run(&run.id, source_mode, &[]).await.unwrap_err(),
                "workflow_resume_requires_reconciliation");
            assert_eq!(app.jobs.get(&run.id).unwrap().unwrap().state, JobState::Failed);
        }
        }
    }

    #[test]
    fn review3_stop_keeps_immediate_barrier_after_pending_cleanup() {
        for kind in ["http", "browser"] {
            let mut job = review3_record();
            job.state = JobState::Cancelling;
            job.result = Some(json!({"journal":{},"pending":[{"key":"original","kind":kind,"args":{}}],
                "dispatch":{"original":{"immediate_intent":true}}}));
            mark_immediate_reconciliation(&mut job);
            native_exec::finish_cancellation(&mut job);
            assert_eq!(job.state, JobState::Failed);
            job.result = None;
            job.metadata.as_mut().unwrap()["pending"] = json!([]);
            assert!(immediate_requires_reconciliation(&job), "{kind}");
            job.metadata.as_mut().unwrap()["journal"] = json!({"original":{"ok":true,"value":null}});
            assert!(!immediate_requires_reconciliation(&job), "confirmed {kind} receipt");
        }
    }

    #[tokio::test]
    async fn review3_stop_before_state_admission_preserves_store() {
        for kind in ["state.set", "state.delete"] {
            let directory = tempfile::tempdir().unwrap();
            let mut app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
            let before = app.workflows.set_state("sample", "value", json!(7), false, None, None, None, "seed").unwrap();
            let source = if kind == "state.set" { "async function main() { await state.set('value',9); }" }
                else { "async function main() { await state.delete('value',1); }" };
            let (run, compiled) = immediate_fixture(&app, kind, source);
            let stop = app.clone_for_task();
            app.immediate_test_before_dispatch = Some(Arc::new(move |id| {
                stop.jobs.cancel(id).unwrap();
                stop.cancel(id);
            }));
            app.advance(run.id.clone(), compiled, Journal::new()).await;
            assert_eq!(app.jobs.get(&run.id).unwrap().unwrap().state, JobState::Cancelled, "{kind}");
            assert_eq!(app.workflows.list_state("sample").unwrap(), vec![before], "{kind}");
        }
    }

    #[tokio::test]
    async fn review3_stop_waits_for_state_receipt() {
        for stable in [false, true] {
        for kind in ["state.set", "state.delete"] {
            let directory = tempfile::tempdir().unwrap();
            let mut app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
            app.workflows.set_state("sample", "value", json!(7), false, None, None, None, "seed").unwrap();
            let source = if kind == "state.set" { "async function main() { await state.set('value',9); }" }
                else { "async function main() { await state.delete('value',1); }" };
            let (run, compiled) = immediate_fixture(&app, kind, source);
            app.jobs.update(&run.id, |job| job.metadata.as_mut().unwrap()["stable_exec_order"] = json!(stable)).unwrap();
            let stop = app.clone_for_task();
            let id = run.id.clone();
            let observed = Arc::new(Mutex::new(Vec::new()));
            let saved = Arc::clone(&observed);
            app.immediate_test_effect = Some(Arc::new(move || {
                stop.jobs.cancel(&id).unwrap();
                stop.cancel(&id);
                saved.lock().unwrap().push(stop.jobs.get(&id).unwrap().unwrap().state);
            }));
            app.advance(run.id.clone(), compiled, Journal::new()).await;
            assert_eq!(*observed.lock().unwrap(), vec![JobState::Cancelling], "{kind}");
            let finished = app.jobs.get(&run.id).unwrap().unwrap();
            assert_eq!(finished.state, JobState::Cancelled, "{kind}");
            let journal: Journal = serde_json::from_value(finished.result.unwrap()["journal"].clone()).unwrap();
            assert_eq!(journal.len(), 1);
            assert!(journal.values().all(JournalValue::is_ok));
            assert_eq!(app.workflows.list_state("sample").unwrap().into_iter().find(|state| state.key == "value").and_then(|state| state.value),
                if kind == "state.set" { Some(json!(9)) } else { None });
        }
        }
    }

    #[test]
    fn review3_execution_graph_unwraps_sequenced_failures() {
        let failed = JournalValue::Err { ok:false, error:"synthetic refusal".into(), rev:1, issued_rev:0 };
        let succeeded = JournalValue::Ok { ok:true, value:json!(42), rev:2, issued_rev:0 };
        let mut job = review3_record();
        job.metadata = Some(json!({"workflow":"sample","journal":{
            "0:browser":JournalValue::Sequenced { settlement:JournalSettlement { order:1, result:Box::new(failed.clone()) } },
            "1:http":failed,
            "2:state.set":JournalValue::Sequenced { settlement:JournalSettlement { order:2, result:Box::new(succeeded) } }
        }}));
        let graph = execution_graph(&job);
        assert_eq!(graph["nodes"][0]["status"], "failed");
        assert_eq!(graph["nodes"][1]["status"], "failed");
        assert_eq!(graph["nodes"][2]["status"], "completed");
    }

    #[test]
    fn review3_run_view_masks_secret_state_pending() {
        let pending = json!([
            {"key":"0:state.set","kind":"state.set","args":{"key":"credential","secret":true,"value":{"nested":"synthetic-private-value"}}},
            {"key":"1:state.set","kind":"state.set","args":{"key":"counter","secret":false,"value":42}}
        ]);
        let mut job = review3_record();
        job.result = Some(json!({"pending":pending}));
        job.metadata = Some(json!({"pending":pending}));
        let original = job.clone();
        let view = run_view(&job);
        for field in ["result", "metadata"] {
            assert_eq!(view[field]["pending"][0]["args"]["value"], "[REDACTED]");
            assert_eq!(view[field]["pending"][1]["args"]["value"], 42);
        }
        assert!(!view.to_string().contains("synthetic-private-value"));
        assert_eq!(job, original);
    }

    #[tokio::test]
    async fn review3_run_reads_apply_status_authorization() {
        let directory = tempfile::tempdir().unwrap();
        let app = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
        let allowed = app.jobs.start("workflow", "legacy-allowed", None).unwrap();
        app.jobs.update(&allowed.id, |job| {
            job.metadata = Some(json!({"workflow":"sample","owner_principal":"owner","owner_instance_id":"another-instance"}));
        }).unwrap();
        let mut denied = Vec::new();
        for (key, metadata) in [
            ("foreign-owner", json!({"workflow":"sample","owner_principal":"different","owner_instance_id":"test-instance"})),
            ("native-foreign-instance", json!({"workflow":"sample","owner_principal":"owner","owner_instance_id":"another-instance","native_exec_policy":"policy"})),
            ("native-unavailable", json!({"workflow":"sample","owner_principal":"owner","owner_instance_id":"test-instance","native_exec_policy":"policy"})),
        ] {
            let job = app.jobs.start("workflow", key, None).unwrap();
            app.jobs.update(&job.id, |job| job.metadata = Some(metadata)).unwrap();
            denied.push(job.id);
        }
        for id in denied {
            let status = app.call(&principal(), catalog::Request::Workflow(catalog::Workflow::Status {
                instance_ref:None, run_id:id.clone()
            })).await.unwrap();
            let graph = app.call(&principal(), catalog::Request::Workflow(catalog::Workflow::Graph {
                instance_ref:None, name:None, run_id:Some(id)
            })).await.unwrap();
            assert_eq!(status.is_error, Some(true));
            assert_eq!(graph.is_error, Some(true));
            assert_eq!(graph.structured_content.unwrap()["code"], status.structured_content.unwrap()["code"]);
        }
        let graph = app.call(&principal(), catalog::Request::Workflow(catalog::Workflow::Graph {
            instance_ref:None, name:None, run_id:Some(allowed.id.clone())
        })).await.unwrap();
        assert_ne!(graph.is_error, Some(true));
        let response = app.call(&principal(), catalog::Request::Workflow(catalog::Workflow::Runs {
            instance_ref:None, name:Some("sample".into()), state:None, limit:Some(1),
            updated_since_ms:None, updated_until_ms:None, created_since_ms:None, newest_by_creation:None, view:None,
        })).await.unwrap().structured_content.unwrap();
        assert_eq!(response["runs"].as_array().unwrap().len(), 1);
        assert_eq!(response["runs"][0]["id"], allowed.id);
    }


    #[test]
    fn review3_http_failure_phase_preserves_safe_retries_and_unknown_barrier() {
        for method in [reqwest::Method::GET, reqwest::Method::HEAD, reqwest::Method::OPTIONS,
            reqwest::Method::POST, reqwest::Method::PUT, reqwest::Method::PATCH, reqwest::Method::DELETE] {
            let replayable = matches!(method, reqwest::Method::GET | reqwest::Method::HEAD | reqwest::Method::OPTIONS);
            assert_eq!(http_method_is_replayable(&method), replayable);
            for error in ["HTTP request timed out", "HTTP transport failed", "HTTP response body failed"] {
                assert_eq!(http_failure_outcome(error.into(), false), error);
                assert_eq!(http_failure_outcome(error.into(), !replayable),
                    if replayable { error } else { UNCONFIRMED_EXTERNAL_EFFECT });
            }
        }
        // A redirected GET cannot erase an earlier POST's uncertain effect.
        let redirected = http_failure_outcome("HTTP redirect limit reached".into(), true);
        assert_eq!(redirected, UNCONFIRMED_EXTERNAL_EFFECT);
        let journal = Journal::from([("0:http".into(), JournalValue::Err {
            ok:false, error:redirected, rev:1, issued_rev:0,
        })]);
        assert!(journal_has_unconfirmed_effect(&journal));
        assert_eq!(native_resume_journal(&journal, false, false, &[]).unwrap_err(),
            "workflow_resume_requires_reconciliation");
    }

