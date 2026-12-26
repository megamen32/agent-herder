use super::*;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn review_native_capacity_does_not_starve_queued_ask() {
    assert_mixed_capacity_progress(true).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn review_queued_ask_does_not_starve_native_capacity() {
    assert_mixed_capacity_progress(false).await;
}

#[cfg(target_os = "linux")]
async fn assert_mixed_capacity_progress(release_model_first: bool) {
    use crate::application::process_bindings::ProcessRuntimeConfig;
    use crate::process::ExecutionStore;
    use native_policy::{NativeExecConfig, NativeExecPolicy};

    struct ControlledTurns(AtomicBool);
    impl WorkflowCompletionReader for ControlledTurns {
        fn completion(
            &self, native: &str, _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            Ok((native == "native-0" && self.0.load(Ordering::SeqCst)).then(|| {
                WorkflowCompletion { message_id: "final".into(), text: "done".into() }
            }))
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let runtime: ProcessRuntimeConfig = serde_json::from_value(json!({
        "version":1,"node_ref":"test-node","worker":std::env::current_exe().unwrap(),
        "execution_root":directory.path().join("processes"),"administrators":["owner"],
        "resources":{"storage_id":"test","authority_node":"test-node","root":directory.path().join("resources"),"schema":"v1","route":{"type":"local"}}
    })).unwrap();
    let mut config: NativeExecConfig = serde_json::from_value(json!({
        "enabled":true,"uid":unsafe{libc::geteuid()},"gid":unsafe{libc::getegid()},
        "allowed_cwds":[workspace],"default_cwd":workspace,
        "isolation":{"kind":"trusted_user"}
    })).unwrap();
    config.max_workflow_processes = 1;
    config.max_owner_processes = 1;
    let policy = NativeExecPolicy::new(
        config, "owner", "test-node", "test-instance", "test-generation",
        &runtime, vec![directory.path().join("owner.db")],
    ).unwrap();
    let executor = Arc::new(NativeExec::new(
        ExecutionStore::open(&runtime.execution_root, &runtime.node_ref).unwrap(),
        runtime.worker.clone(), policy, principal(), "test-instance".into(),
    ));
    // Occupy native admission without launching a worker process.
    let held = executor.prepare("owner", "held-native-slot", "0:exec",
        &json!({"argv":["/bin/true"]})).unwrap();
    // The ordinary RetryingChild fixture only acknowledges an interrupt.
    // Real confirmed STOP also persists a hold, which the cancellation gate
    // requires before it can retire an active child.
    struct ConfirmingChild(RetryingChild);
    impl ApplicationPort for ConfirmingChild {
        fn call<'a>(
            &'a self, identity: &'a ConnectionIdentity, request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                let is_stop = matches!(request, catalog::Request::Stop(_));
                let mut result = self.0.call(identity, request).await?;
                if is_stop {
                    result = CallToolResult::structured(json!({
                        "hold":"active", "native_interrupt":"acknowledged"
                    }));
                }
                Some(result)
            })
        }
    }
    let child = Arc::new(ConfirmingChild(RetryingChild::default()));
    let turns = Arc::new(ControlledTurns(false.into()));
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap()
        .with_host(WorkflowHost {
            identity: principal(), create: child.clone(), create_resolver: None,
            deliver: child.clone(), mcp: RelayLink::off(RelayOffReason::NoPin), callback: None, reader: turns.clone(),
            instance_ref: "test-instance".into(),
            cwd: directory.path().to_string_lossy().into_owned(), reads: OnceLock::new(),
        }).with_native_exec(executor.clone());
    app.slots.lock().unwrap().limits.insert(("test-instance".into(), "sol".into()), 1);
    let first = app.start_run("occupied-model".into(),
        "async function main() { return await ask('first', {model:'sol', retries:0}); }".into(),
        Value::Null).unwrap();
    wait_for_dispatch(&app, &first.id, "dispatched").await;
    let second = app.start_run("queued-mixed".into(),
        "async function main() { return await Promise.race([ask('second', {model:'sol', retries:0}), exec({argv:['/bin/true']})]); }".into(),
        Value::Null).unwrap();
    wait_for_dispatch(&app, &second.id, "queued_for_slot").await;
    assert_ne!(first_dispatch(&app, &second.id)["dispatched"], true);

    if release_model_first {
        // Free only the model slot. Native capacity stays occupied.
        turns.0.store(true, Ordering::SeqCst);
        assert_eq!(terminal_with_ticks(&app, &first.id).await.state, JobState::Completed);
        wait_for_dispatch(&app, &second.id, "dispatched").await;
        let mixed = app.jobs.get(&second.id).unwrap().unwrap().result.unwrap();
        assert!(mixed["dispatch"]["1:exec"]["nativeExec"].is_null(),
            "ask must be admitted before the queued exec obtains a native slot");
        app.jobs.cancel(&second.id).unwrap();
        app.cancel(&second.id);
        executor.cancel("owner", "held-native-slot", &held).unwrap();
    } else {
        // Free only the native slot. The first model turn remains pending.
        executor.cancel("owner", "held-native-slot", &held).unwrap();
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let mixed = app.jobs.get(&second.id).unwrap().unwrap().result.unwrap();
                if !mixed["dispatch"]["1:exec"]["nativeExec"].is_null() {
                    assert_eq!(mixed["dispatch"]["0:agent.ask"]["queued_for_slot"], true);
                    assert_ne!(mixed["dispatch"]["0:agent.ask"]["dispatched"], true);
                    break;
                }
                app.tick();
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("native admission must progress before model capacity is released");
        assert_eq!(app.jobs.get(&first.id).unwrap().unwrap().state, JobState::Waiting);
        app.jobs.cancel(&second.id).unwrap();
        app.cancel(&second.id);
        app.jobs.cancel(&first.id).unwrap();
        app.cancel(&first.id);
    }
    assert_eq!(terminal_with_ticks(&app, &second.id).await.state, JobState::Cancelled);
    if !release_model_first {
        assert_eq!(terminal_with_ticks(&app, &first.id).await.state, JobState::Cancelled);
    }
}

#[test]
fn failed_workflow_record_clears_suspended_pending_calls() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "pending-test", None)
        .unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.result = Some(json!({"pending": [{"kind": "agent.ask"}]}));
        })
        .unwrap();
    application.record(
        &job.id,
        JobState::Failed,
        Some("create session rejected".into()),
        None,
        json!({}),
    );
    let saved = application.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(saved.state, JobState::Failed);
    assert_eq!(saved.error.as_deref(), Some("create session rejected"));
    assert_eq!(saved.result.unwrap()["pending"], json!([]));
}

#[test]
fn webhook_trigger_matches_source_event_and_payload_fields() {
    let trigger =
        json!({"source":"github","event":"check_suite","match":{"conclusion":"failure"}});
    let event =
        json!({"source":"github","event":"check_suite","payload":{"conclusion":"failure"}});
    assert!(webhook_matches(&trigger, &event));
    assert!(!webhook_matches(
        &trigger,
        &json!({"source":"github","event":"check_suite","payload":{"conclusion":"success"}})
    ));
}

#[test]
fn github_signature_uses_hmac_sha256_and_rejects_modified_requests() {
    let secret = [0x0b; 20];
    let body = b"Hi There";
    let signature = "sha256=b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7";
    assert!(verify_github_signature(&secret, body, signature));
    assert!(!verify_github_signature(&secret, b"Hi there", signature));
    assert!(!verify_github_signature(&secret, body, "sha1=invalid"));
}

#[test]
fn create_result_accepts_direct_and_reconciled_task_shapes() {
    assert_eq!(
        session_ref_from_create_content(&json!({
            "session_ref": "direct",
            "address": {"native_session_id": "native-direct"}
        })),
        Some(("direct".into(), Some("native-direct".into())))
    );
    assert_eq!(
        session_ref_from_create_content(&json!({
            "create": {
                "session_ref": "reconciled",
                "address": {"nativeSessionId": "native-reconciled"}
            }
        })),
        Some(("reconciled".into(), Some("native-reconciled".into())))
    );
    assert_eq!(
        session_ref_from_create_content(&json!({"_herder_create_task": "task"})),
        None
    );
}
