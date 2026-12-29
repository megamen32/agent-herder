use super::*;
use super::native_exec::ExecJournal;

#[test]
fn ask_route_type_checks() {
    validate_source("export default async function main() {\n  return await ask<string>('x', { route: [{ model: 'gpt-6.1-terra', retries: 3, backoffMs: 10000, timeoutMs: 1800000 }, { model: 'gpt-6.2-sol' }, { instance: 'opencode-noticeplace-local', model: 'zai-coding-plan/glm-5.4', cwd: '/tmp' }] });\n}").unwrap();
}

#[test]
fn checked_in_review_workflow_type_checks_against_the_facade() {
    validate_source(include_str!("../../../../../deploy/workflows/code-review-ci.ts")).unwrap();
}

#[test]
fn remote_answer_errors_when_completed_turn_has_no_prompt_in_incomplete_page() {
    let messages = json!({"page": {
        "complete": false,
        "messages": vec![json!({"role": "assistant", "id": "answer", "text": "done"}); 200]
    }});
    let error = remote_answer(
        &json!({"status": "idle", "event": "completed"}),
        &messages,
        None,
        None,
    )
    .unwrap_err();
    assert!(error.contains("user prompt"), "{error}");
}

#[test]
fn remote_answer_waits_for_a_finished_turn_and_ignores_older_replies() {
    let messages = json!({"page": {"messages": [
        {"role": "assistant", "id": "old", "text": "old"},
        {"role": "user", "id": "prompt", "text": "prompt"},
        {"role": "assistant", "id": "blank", "text": "  "},
        {"role": "assistant", "id": "answer-1", "text": "new"},
    ]}});
    assert_eq!(
        remote_answer(&json!({"status": "running"}), &messages, None, None),
        Ok(None)
    );
    assert_eq!(
        remote_answer(
            &json!({"status": "idle", "event":"completed", "failure": null}),
            &messages,
            None,
            None
        ),
        Ok(Some(WorkflowCompletion {
            message_id: "answer-1".into(),
            text: "new".into(),
        }))
    );
    assert_eq!(
        remote_answer(
            &json!({"status":"idle","event":"completed"}),
            &messages,
            Some("answer-1"),
            None
        ),
        Ok(None)
    );
    assert!(
        remote_answer(
            &json!({"status": "idle", "failure": "quota"}),
            &messages,
            None,
            None
        )
        .is_err()
    );
    assert!(remote_answer(&json!({"status": "failed"}), &messages, None, None).is_err());
}

#[test]
fn an_unconfirmed_delivery_counts_as_sent() {
    let landed = |code: &str| {
        delivery_may_have_landed(&CallToolResult::structured_error(json!({"code": code})))
    };
    assert!(landed("outcome_unknown"));
    assert!(landed("idempotency_conflict"));
    assert!(!landed("delivery_refused"));
}

#[test]
fn ask_route_passes_the_step_instance_to_the_dispatch() {
    let source = "async function main() { return await ask('p', { route: [{ instance: 'opencode-x', model: 'glm', cwd: '/w' }] }); }";
    assert!(!PRELUDE.contains("instance_ref: step.instance_ref"));
    let StepResult::Suspended(pending) = run_step(source, &Journal::new(), &Value::Null) else {
        panic!("ask suspends on its first dispatch");
    };
    assert_eq!(pending[0].args["instance"], "opencode-x");
    assert!(pending[0].args.get("instance_ref").is_none());
    assert_eq!(pending[0].args["cwd"], "/w");
}

#[test]
fn native_exec_facade_types_and_parallel_positions_are_exposed() {
    let source = r#"export default async function main() {
            return await Promise.all([
                exec({ argv: ["printf", "first"] }),
                exec({ argv: ["printf", "second"], stdin: "Привет", env: { LANG: "C.UTF-8" } })
            ]);
        }"#;
    let compiled = compile_workflow(source).expect("exec API must type-check");
    let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null)
    else {
        panic!("native exec must suspend as durable process calls");
    };
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].key, "0:exec");
    assert_eq!(pending[1].key, "1:exec");
    assert_eq!(pending[0].kind, "exec");
    assert_eq!(pending[1].args["stdin"], "Привет");
    let api = builtin_workflows()
        .into_iter()
        .find(|workflow| workflow.name == "example.api")
        .expect("built-in API");
    assert!(api.source.contains("interface ExecOptions"));
    assert!(api.source.contains("interface ExecResult"));
}

#[tokio::test]
async fn native_exec_default_denial_is_structured_without_a_host_or_session() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("state.db")).unwrap();
    let job = application
        .start_run(
            "exec-denied".into(),
            r#"
            export default async function main() {
                try { await exec({ argv: ["true"] }); }
                catch (error: any) { return { code: error.code }; }
                throw new Error("native execution unexpectedly authorized");
            }
        "#
            .into(),
            Value::Null,
        )
        .unwrap();
    let finished = terminal_with_ticks(&application, &job.id).await;
    assert_eq!(finished.state, JobState::Completed);
    assert_eq!(
        finished.result.unwrap(),
        json!({"code":"exec_not_authorized"})
    );
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[test]
fn unavailable_native_backend_does_not_confirm_an_accepted_receipt() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("state.db")).unwrap();
    assert!(app.native_exec.is_none());
    let original = app.jobs.start("workflow", "accepted-exec", None).unwrap();
    let descriptor = json!({
        "executionId":"exec-id", "optionsHash":"hash", "principal":"owner",
        "instance":"instance", "runId":original.id, "stepKey":"0:exec",
        "policyGeneration":"generation", "timeoutMs":100
    });
    app.jobs.update(&original.id, |job| {
        job.state = JobState::Cancelling;
        job.metadata = Some(json!({
            "owner_principal":"owner", "owner_instance_id":"instance",
            "native_exec_policy":"generation"
        }));
        job.result = Some(json!({
            "journal":{}, "pending":[],
            "dispatch":{"0:exec":{"nativeExec":descriptor}}
        }));
    }).unwrap();
    let job = app.jobs.get(&original.id).unwrap().unwrap();
    assert_eq!(app.validate_resume_outputs(&job), Err("exec_not_authorized"));
    assert!(!app.cancel_exec_calls(&job));
    let refreshed = app.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(refreshed.state, JobState::Cancelling);
    assert_eq!(refreshed.result.as_ref().unwrap()["dispatch"]["0:exec"]["nativeExec"], descriptor);
    assert!(refreshed.result.as_ref().unwrap()["journal"].as_object().unwrap().is_empty());
}

#[test]
fn workflow_access_decisions_preserve_legacy_scope_and_native_instance() {
    for (caller, owner, expected) in [
        (None, None, false),
        (None, Some("alice"), false),
        (Some("alice"), None, true),
        (Some("alice"), Some("alice"), true),
        (Some("mallory"), Some("alice"), false),
    ] {
        assert_eq!(workflow_caller_allowed(caller, owner), expected);
    }
    for (caller, host, saved, native, instance_matches, expected) in [
        (
            Some("alice"),
            Some("alice"),
            Some("alice"),
            false,
            false,
            true,
        ),
        (
            Some("alice"),
            Some("alice"),
            Some("alice"),
            true,
            false,
            false,
        ),
        (
            Some("alice"),
            Some("alice"),
            Some("alice"),
            true,
            true,
            true,
        ),
        (
            Some("mallory"),
            Some("alice"),
            Some("alice"),
            false,
            true,
            false,
        ),
        (
            Some("alice"),
            Some("alice"),
            Some("mallory"),
            false,
            true,
            false,
        ),
        (
            Some("alice"),
            Some("mallory"),
            Some("alice"),
            false,
            true,
            false,
        ),
        (Some("alice"), Some("alice"), None, false, false, true),
        (Some("alice"), None, Some("alice"), false, false, true),
        (Some("alice"), None, None, false, false, true),
        (None, None, None, false, true, false),
    ] {
        assert_eq!(
            workflow_job_access_allowed(caller, host, saved, native, instance_matches),
            expected,
            "caller={caller:?} host={host:?} saved={saved:?} native={native} instance={instance_matches}"
        );
    }
}

#[tokio::test]
async fn shared_owner_can_read_and_cancel_legacy_workflow_from_another_instance() {
    let directory = tempfile::tempdir().unwrap();
    let application = hosted(
        directory.path(),
        Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
    );
    let original = application
        .jobs
        .start("workflow", "shared-owner", None)
        .unwrap();
    application
        .jobs
        .update(&original.id, |job| {
            job.metadata = Some(json!({
                "owner_principal":"owner", "owner_instance_id":"another-instance"
            }));
        })
        .unwrap();
    for request in [
        catalog::Request::Workflow(catalog::Workflow::Status {
            instance_ref: None,
            run_id: original.id.clone(),
        }),
        catalog::Request::Workflow(catalog::Workflow::Cancel {
            instance_ref: None,
            run_id: original.id.clone(),
        }),
    ] {
        let response = application.call(&principal(), request).await.unwrap();
        assert_ne!(response.is_error, Some(true), "{response:?}");
        assert_eq!(
            response.structured_content.unwrap()["run"]["id"],
            original.id
        );
    }
}

#[tokio::test]
async fn native_exec_policy_keeps_cross_instance_access_denied_for_the_same_principal() {
    let directory = tempfile::tempdir().unwrap();
    let application = hosted(
        directory.path(),
        Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
    );
    let original = application
        .jobs
        .start("workflow", "native-instance", None)
        .unwrap();
    application
        .jobs
        .update(&original.id, |job| {
            job.metadata = Some(json!({
                "owner_principal":"owner", "owner_instance_id":"another-instance",
                "native_exec_policy":"trusted-generation"
            }));
        })
        .unwrap();
    for request in [
        catalog::Request::Workflow(catalog::Workflow::Status {
            instance_ref: None,
            run_id: original.id.clone(),
        }),
        catalog::Request::Workflow(catalog::Workflow::Cancel {
            instance_ref: None,
            run_id: original.id.clone(),
        }),
        catalog::Request::Workflow(catalog::Workflow::Artifact {
            instance_ref: None,
            run_id: original.id.clone(),
            id: "synthetic-artifact".into(),
        }),
        catalog::Request::Workflow(catalog::Workflow::Resume {
            instance_ref: None,
            run_id: original.id.clone(),
            source: None,
            rerun: vec![],
                reconciliation: None,
        }),
    ] {
        let response = application.call(&principal(), request).await.unwrap();
        assert_eq!(response.is_error, Some(true));
        assert_eq!(response.structured_content.unwrap()["code"], "unauthorized");
    }
    for request in [
        catalog::Request::JobGet(catalog::JobGet {
            instance_ref: None,
            job_id: original.id.clone(),
        }),
        catalog::Request::JobCancel(catalog::JobCancel {
            instance_ref: None,
            job_id: original.id.clone(),
        }),
    ] {
        let response = application.call_jobs(&principal(), request).await.unwrap();
        assert_eq!(response.is_error, Some(true));
        assert_eq!(response.structured_content.unwrap()["code"], "unauthorized");
    }
    let response = application
        .call_jobs(
            &principal(),
            catalog::Request::JobList(catalog::JobList {
                instance_ref: None,
                limit: None,
            }),
        )
        .await
        .unwrap();
    assert_eq!(response.structured_content.unwrap()["jobs"], json!([]));
    assert_eq!(
        application.jobs.get(&original.id).unwrap().unwrap().state,
        original.state
    );
}

#[tokio::test]
async fn native_exec_run_identity_cannot_be_read_or_cancelled_by_another_principal() {
    let directory = tempfile::tempdir().unwrap();
    let application = hosted(
        directory.path(),
        Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
    );
    let original = application
        .start_run(
            "owner-bound".into(),
            "export default async function main() { await sleep(60000); }".into(),
            Value::Null,
        )
        .unwrap();
    let foreign = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("foreign".into()),
        }),
        None,
    );
    for request in [
        catalog::Request::Workflow(catalog::Workflow::Status {
            instance_ref: None,
            run_id: original.id.clone(),
        }),
        catalog::Request::Workflow(catalog::Workflow::Cancel {
            instance_ref: None,
            run_id: original.id.clone(),
        }),
    ] {
        let response = application.call(&foreign, request).await.unwrap();
        assert_eq!(response.is_error, Some(true));
        assert_eq!(response.structured_content.unwrap()["code"], "unauthorized");
    }
    assert_ne!(
        application.jobs.get(&original.id).unwrap().unwrap().state,
        JobState::Cancelled
    );
}

#[test]
fn native_exec_nested_parallel_replay_preserves_recorded_resolution_order() {
    let source = r#"async function main() {
            return await Promise.all([
                (async () => { await exec({argv:["a1"]}); return await exec({argv:["a2"]}); })(),
                (async () => { await exec({argv:["b1"]}); return await exec({argv:["b2"]}); })()
            ]);
        }"#;
    let mut journal = Journal::new();
    let saved = |name: &str, order: u64| {
        let mut value: ExecJournal = serde_json::from_value(json!({
            "optionsHash":native_exec::options_hash(&json!({"argv":[name]})),
            "resolutionOrder":order,
        }))
        .expect("native result records its original resolution order");
        value.value = Some(json!(name));
        JournalValue::Exec { rev: 0, issued_rev: 0, native_exec: value }
    };
    journal.insert("1:exec".into(), saved("b1", 0));
    let StepResult::Suspended(partial) = run_step(source, &journal, &Value::Null) else {
        panic!("a1 and b2 pending");
    };
    assert_eq!(
        partial
            .iter()
            .map(|call| (call.key.as_str(), call.args["argv"][0].as_str().unwrap()))
            .collect::<Vec<_>>(),
        vec![("0:exec", "a1"), ("2:exec", "b2")]
    );
    journal.insert("0:exec".into(), saved("a1", 1));
    journal.insert("2:exec".into(), saved("b2", 2));
    let StepResult::Suspended(remaining) = run_step(source, &journal, &Value::Null) else {
        panic!("a2 retains its original branch position after restart");
    };
    assert_eq!(
        remaining,
        vec![PendingCall {
            key: "3:exec".into(),
            kind: "exec".into(),
            args: json!({"argv":["a2"]}),
            issued_rev: 0,
        }]
    );
    journal.insert("3:exec".into(), saved("a2", 3));
    assert_eq!(
        run_step(source, &journal, &Value::Null),
        StepResult::Completed(json!(["a2", "b2"]))
    );
}
