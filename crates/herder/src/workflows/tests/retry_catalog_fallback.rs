use super::*;

#[tokio::test]
async fn workflow_catalog_refusal_retries_or_uses_explicit_fallback() {
    struct CatalogChild {
        child: Arc<RetryingChild>,
        code: &'static str,
        models: Mutex<Vec<Option<String>>>,
    }
    impl ApplicationPort for CatalogChild {
        fn call<'a>(
            &'a self,
            identity: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                if let catalog::Request::Create(catalog::Create::Named { model, .. }) = &request
                {
                    let first = {
                        let mut models = self.models.lock().unwrap();
                        models.push(model.clone());
                        models.len() == 1
                    };
                    if first {
                        return Some(CallToolResult::structured_error(
                            json!({"code":self.code,"effect":"none","message":if self.code == "auth" { "worker start refused: 401" } else { "catalog unavailable" }}),
                        ));
                    }
                }
                self.child.call(identity, request).await
            })
        }
    }
    struct Completed;
    impl WorkflowCompletionReader for Completed {
        fn completion(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            Ok(Some(WorkflowCompletion {
                message_id: "final".into(),
                text: "done".into(),
            }))
        }
    }
    for (code, route, expected, state) in [
        (
            "auth",
            "[{ model: 'gpt-6.1-terra' }, { model: 'gpt-6.2-sol' }]",
            vec!["gpt-6.1-terra", "gpt-6.2-sol"],
            JobState::Completed,
        ),
        (
            "502",
            "[{ model: 'gpt-6.1-terra', retries: 0 }, { model: 'gpt-6.2-sol' }]",
            vec!["gpt-6.1-terra", "gpt-6.2-sol"],
            JobState::Completed,
        ),
        (
            "busy",
            "[{ model: 'gpt-6.1-terra', retries: 0 }, { model: 'gpt-6.2-sol' }]",
            vec!["gpt-6.1-terra"],
            JobState::Failed,
        ),
        (
            "model_catalog_unavailable",
            "[{ model: 'gpt-6.1-terra', retries: 2, backoffMs: 1 }]",
            vec!["gpt-6.1-terra", "gpt-6.1-terra"],
            JobState::Completed,
        ),
        (
            "unsupported_model",
            "[{ model: 'gpt-6.1-terra', retries: 2 }, { model: 'gpt-6.2-sol' }]",
            vec!["gpt-6.1-terra", "gpt-6.2-sol"],
            JobState::Completed,
        ),
        (
            "account_not_allowed",
            "[{ model: 'gpt-6.1-terra', retries: 2 }, { model: 'gpt-6.2-sol' }]",
            vec!["gpt-6.1-terra", "gpt-6.2-sol"],
            JobState::Completed,
        ),
        (
            // The first owner's create was refused before a worker saw the item.
            "owner_adapter_unavailable",
            "[{ model: 'fast-agent', retries: 2, backoffMs: 1 }, { model: 'glm' }]",
            vec!["fast-agent", "glm"],
            JobState::Completed,
        ),
        (
            "unsupported_model",
            "[{ model: 'gpt-6.1-terra' }, {}]",
            vec!["gpt-6.1-terra"],
            JobState::Failed,
        ),
        (
            "unsupported_model",
            "[{ model: 'gpt-6.1-terra' }, { model: 'other-model' }]",
            vec!["gpt-6.1-terra"],
            JobState::Failed,
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RetryingChild::default());
        let catalog = Arc::new(CatalogChild {
            child: child.clone(),
            code,
            models: Mutex::new(Vec::new()),
        });
        let mut application = retry_host(directory.path(), &child, Arc::new(Completed));
        Arc::get_mut(application.host.as_mut().unwrap())
            .unwrap()
            .create = catalog.clone();
        let guarded = matches!(code, "auth" | "502" | "busy");
        let source = format!(
            "async function main() {{ return await ask('work', {{ onlyUnsent: {guarded}, route: {route} }}); }}"
        );
        compile_workflow(&source).unwrap();
        let run = application
            .start_run("catalog-retry".into(), source, Value::Null)
            .unwrap();
        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(done.state, state, "{code}: {:?}", done.error);
        assert_eq!(
            *catalog.models.lock().unwrap(),
            expected
                .into_iter()
                .map(|s| Some(s.to_owned()))
                .collect::<Vec<_>>()
        );
        if code == "owner_adapter_unavailable" {
            assert_eq!(done.result, Some(json!("done")));
            let events = child.0.lock().unwrap();
            assert_eq!(events.len(), 2, "{events:?}");
            assert_eq!(events[0]["op"], "create");
            assert_eq!(events[0]["model"], "glm");
            assert_eq!(events[1]["op"], "deliver");
        }
    }
}

/// A place that cannot serve the item hands it to the next model of the route in the same run,
/// and that model hears that work may already be begun. Other permanent refusals still end the ask.
#[tokio::test]
async fn workflow_refused_place_goes_on_to_the_next_model() {
    let route = "[{ model: 'flash', retries: 2, backoffMs: 1 }, { model: 'terra' }]";
    let free_route = "[{ model: 'flash', retries: 0 }, { model: 'terra' }]";
    for (error, route, next) in [
        // The harness ends the turn itself: the provider refused the sign-in.
        (
            r#"OpenCode turn reported an error: {"cause":"auth","class":null,"httpStatus":401,"message":"身份验证失败。"}"#,
            route,
            true,
        ),
        (
            r#"OpenCode turn reported an error: {"cause":"auth","class":null,"httpStatus":403,"message":"forbidden"}"#,
            route,
            true,
        ),
        (
            r#"Error: {"kind":"auth","message":"worker start refused: 401"}"#,
            route,
            true,
        ),
        (
            r#"{"kind":"auth","message":"worker start refused: 403"}"#,
            route,
            true,
        ),
        // The free limit of the harness is used up.
        (
            r#"OpenCode turn reported an error: {"cause":"other","class":"provider.free-limit","httpStatus":429,"message":"free limit reached"}"#,
            free_route,
            true,
        ),
        // A bad request is no reason to try another model.
        (
            r#"OpenCode turn reported an error: {"cause":"other","class":null,"httpStatus":400,"message":"invalid_request"}"#,
            route,
            false,
        ),
        // A refusal that is not the end of the turn stays as it is.
        ("unauthorized 401", route, false),
    ] {
        let (done, events) = workflow_retry_case(error, route).await;
        let models: Vec<_> = events
            .iter()
            .filter(|event| event["op"] == "create")
            .map(|event| event["model"].clone())
            .collect();
        if next {
            assert_eq!(done.result, Some(json!("done")), "{error}: {done:?}");
            assert_eq!(models, [json!("flash"), json!("terra")], "{error}");
            let handoff = events
                .iter()
                .filter(|event| event["op"] == "deliver")
                .nth(1)
                .and_then(|event| event["text"].as_str())
                .unwrap_or_default();
            assert!(handoff.contains("original prompt") && handoff.contains("check git log"), "{error}: {handoff}");
        } else {
            assert_eq!(done.state, JobState::Failed, "{error}");
            assert_eq!(models, [json!("flash")], "{error}");
        }
    }
}

#[tokio::test]
async fn workflow_read_retry_consumes_original_turn_answer() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let application = retry_host(
        directory.path(),
        &child,
        Arc::new(RetryObservation {
            events: child.clone(),
            error: "transport timeout",
            terminal: false,
        }),
    );
    let run = application
        .start_run(
            "read-retry".into(),
            "async function main() { return await ask('work', { backoffMs: 1 }); }".into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.result, Some(json!("done")), "{done:?}");
    let events = child.0.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event["op"] == "deliver")
            .count(),
        1,
        "{events:?}"
    );
    let reads: Vec<_> = events
        .iter()
        .filter(|event| event["op"] == "observe")
        .collect();
    assert_eq!(reads.len(), 2);
    assert!(reads.iter().all(|event| event["turn"] == "fixture-turn"));
    assert_eq!(
        done.metadata.unwrap()["dispatch"]["0:agent.ask"]["read_error"],
        json!({"code":"timeout","summary":"Codex read timed out"})
    );
}

#[tokio::test]
async fn workflow_read_retry_expires_without_redelivery() {
    struct Unavailable;
    impl WorkflowCompletionReader for Unavailable {
        fn completion(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            unreachable!()
        }
        fn observe(&self, _: &str, _: Option<&str>, _: Option<&str>) -> AskObservation {
            AskObservation {
                read_error: Some(WorkflowReadError::ServiceUnavailable),
                ..AskObservation::default()
            }
        }
    }
    for options in ["timeoutMs: 500, retries: 2", "retries: 2"] {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RetryingChild::default());
        let application = retry_host(directory.path(), &child, Arc::new(Unavailable));
        let run = application
            .start_run(
                "read-deadline".into(),
                format!(
                    "async function main() {{ return await ask('work', {{ {options} }}); }}"
                ),
                Value::Null,
            )
            .unwrap();
        wait_for_dispatch(&application, &run.id, "dispatched").await;
        application.jobs.update(&run.id, |job| {
            job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["read_retry_started_at"] = json!(1);
        }).unwrap();
        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(done.state, JobState::Failed);
        assert!(
            done.error
                .unwrap()
                .contains("Codex read service unavailable")
        );
        assert_eq!(
            child
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|event| event["op"] == "deliver")
                .count(),
            1
        );
    }
}

#[test]
fn workflow_fleet_read_preserves_error_category() {
    use crate::adapters::codex::{connection::RpcError, read::CodexReadError};
    assert_eq!(
        workflow_read_error_code(Some("owner_read_cooling_down")),
        Some(WorkflowReadError::Timeout)
    );
    for (code, expected, retryable) in [
        (403, WorkflowReadError::Unauthorized, false),
        (503, WorkflowReadError::ServiceUnavailable, true),
    ] {
        let local = workflow_read_error(CodexReadError::Rpc(RpcError::Remote {
            request_id: 1,
            code: Some(code),
            message: "private provider details".into(),
        }));
        let remote = workflow_read_error_code(Some(local.code())).unwrap();
        assert_eq!(remote, expected);
        assert_eq!(remote.retryable(), retryable);
    }
}

#[test]
fn workflow_legacy_ask_replays_sleep_and_recovery_log() {
    let source =
        "async function main() { return await ask('work', { retries: 1, backoffMs: 10 }); }";
    let mut journal = Journal::from([(
        "0:agent.ask".into(),
        JournalValue::Err {
            ok: false,
            error: "503".into(),
            rev: 0,
            issued_rev: 0,
        },
    )]);
    for (key, value) in [
        ("1:sleep", Value::Null),
        ("2:agent.ask", json!("done")),
        ("3:log", Value::Null),
    ] {
        let StepResult::Suspended(pending) =
            run_step_with_ask_keys(source, &journal, &Value::Null, false)
        else {
            panic!("expected {key}");
        };
        assert_eq!(pending[0].key, key);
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
    assert_eq!(
        run_step_with_ask_keys(source, &journal, &Value::Null, false),
        StepResult::Completed(json!("done"))
    );
}

#[test]
fn workflow_receipt_deadline_defaults_and_respects_max_ms() {
    let mut call = PendingCall {
        key: "0:agent.ask".into(),
        kind: "agent.ask".into(),
        args: json!({}),
        issued_rev: 0,
    };
    let dispatch = json!({"awaiting_receipt":true,"dispatched_at":5000,"started_at":1000});
    assert_eq!(delivery_receipt_deadline(&call, &dispatch), Some(35_000));
    call.args["max_ms"] = json!(8000);
    assert_eq!(delivery_receipt_deadline(&call, &dispatch), Some(9000));
}

#[tokio::test]
async fn workflow_idle_probe_requires_persisted_claim() {
    let directory = tempfile::tempdir().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let application = hosted(directory.path(), Arc::new(FakeChild(requests.clone())));
    let call = PendingCall {
        key: "0:agent.ask".into(),
        kind: "agent.ask".into(),
        args: json!({"timeout_ms":1}),
        issued_rev: 0,
    };
    let journal = Journal::new();
    let dispatch =
        json!({"session_ref":"child-session","turn_id":"turn-1","last_activity_at":1});
    let job = application.jobs.start("workflow", "claim", None).unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result =
                Some(json!({"dispatch":{&call.key:dispatch}, "pending":[call], "journal":{}}));
        })
        .unwrap();
    let tmp = WorkflowApplication::workflow_jobs_path(&directory.path().join("owner.db"))
        .with_extension("tmp");
    fs::create_dir(&tmp).unwrap();
    application.poll_ask_timeout(
        &job.id,
        "",
        &journal,
        &call,
        &dispatch,
        application.host.as_ref().unwrap(),
    );
    tokio::task::yield_now().await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    fs::remove_dir(&tmp).unwrap();
    application.poll_ask_timeout(
        &job.id,
        "",
        &journal,
        &call,
        &dispatch,
        application.host.as_ref().unwrap(),
    );
    tokio::task::yield_now().await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn workflow_transient_retry_uses_the_same_native_session() {
    let (done, events) = workflow_retry_case(
        "Codex turn reported an error",
        "[{ model: 'sol', backoffMs: 1 }]",
    )
    .await;
    assert_eq!(done.result, Some(json!("done")), "{done:?}");
    assert_eq!(
        events
            .iter()
            .filter(|event| event["op"] == "create")
            .count(),
        1
    );
    assert_eq!(events[2]["native"], "native-0");
    assert_eq!(events[4]["native"], "native-0");
    assert_eq!(events[1]["ref"], events[3]["ref"]);
    let prompt = events[3]["text"].as_str().unwrap();
    assert!(
        prompt.contains("Codex turn reported an error") && prompt.contains("check git status")
    );
    assert!(!prompt.contains("original prompt"));
    assert_eq!(
        done.metadata.unwrap()["dispatch"]["0:agent.ask:0:2"]["continued_from"],
        "0:agent.ask"
    );
}
