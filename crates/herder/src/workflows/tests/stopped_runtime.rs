use super::*;

/// herder stops by dropping its runtime. From then on tokio cancels every new blocking task,
/// while a workflow that was already advancing still runs to its next step.
#[test]
fn a_run_cut_by_the_stop_of_herder_continues_after_the_start() {
    let directory = tempfile::tempdir().unwrap();
    let child = || Arc::new(FakeChild(Arc::new(AtomicUsize::new(0))));
    let app = hosted(directory.path(), child());
    let (run, source) = immediate_fixture(&app, "cut", "async function main() { return 42; }");

    let stopping = tokio::runtime::Runtime::new().unwrap();
    let handle = stopping.handle().clone();
    stopping.shutdown_background();
    handle.block_on(app.advance_with_cursor(run.id.clone(), source, Journal::new(), None));

    let cut = app.jobs.get(&run.id).unwrap().unwrap();
    assert_eq!((cut.state, cut.error), (JobState::Running, None));
    drop(app);

    let started = tokio::runtime::Runtime::new().unwrap();
    let after = started.block_on(async {
        let app = hosted(directory.path(), child());
        terminal_with_ticks(&app, &run.id).await
    });
    assert_eq!((after.state, after.result, after.error), (JobState::Completed, Some(json!(42)), None));
}

#[tokio::test]
async fn a_followed_pr_read_interrupted_by_restart_is_retried_and_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(FakeChild(Arc::new(AtomicUsize::new(0))));
    let app = hosted(directory.path(), child.clone());
    let source = "async function main() { async function followChecks() { try { await herder('goal_list', {}); } catch {} } await followChecks(); return 42; }";
    let (run, compiled) = immediate_fixture(&app, "follow-checks-restart", source);
    let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else {
        panic!("followChecks must suspend on its read")
    };
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, "herder");
    assert_eq!(pending[0].args["tool"], "goal_list");
    let journal = Journal::from([(
        pending[0].key.clone(),
        JournalValue::Err { ok: false, error: UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 1, issued_rev: 0 },
    )]);
    app.jobs.update(&run.id, |job| {
        job.result = Some(json!({"source":compiled,"journal":journal,"pending":pending,"dispatch":{}}));
    }).unwrap();
    drop(app);

    let restarted = hosted(directory.path(), child);
    let finished = terminal_with_ticks(&restarted, &run.id).await;
    assert_eq!((finished.state, finished.result, finished.error),
        (JobState::Completed, Some(json!(42)), None));
}

/// The saved record of a run whose first call was cut by a stop of herder, opened by the next herder.
async fn after_a_cut(source: &str) -> JobRecord {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(FakeChild(Arc::new(AtomicUsize::new(0))));
    let app = hosted(directory.path(), child.clone());
    let (run, compiled) = immediate_fixture(&app, "cut-call", source);
    let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else {
        panic!("the script must stop at its call")
    };
    let journal = Journal::from([(
        pending[0].key.clone(),
        JournalValue::Err { ok: false, error: UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 1, issued_rev: 0 },
    )]);
    app.jobs.update(&run.id, |job| {
        job.result = Some(json!({"source":compiled,"journal":journal,"pending":pending,"dispatch":{}}));
    }).unwrap();
    drop(app);
    terminal_with_ticks(&hosted(directory.path(), child), &run.id).await
}

/// Live 29.12.2026: 21 ticks of autopilot-discovery, 14 waits of bezbrowser-chat and 4 reads of dots-hourly ended with
/// workflow_effect_unconfirmed. This host has no relay, so a call that is asked again answers with the relay's own error.
#[tokio::test]
async fn calls_that_may_be_repeated_go_on_after_a_restart() {
    for call in [
        "autopilot()",
        "mcp('mcp:shell:server-100:agent-herder', 'session_messages', {session_ref:'session:a', last:1})",
        "mcp('mcp:shell:server-100:bezbrowser', 'browser_chat', {action:'wait'}, {onCut:'repeat'})",
    ] {
        let done = after_a_cut(&format!("async function main() {{ try {{ await {call}; }} catch (error) {{ if (String(error).includes('workflow_')) return String(error); }} return 42; }}")).await;
        assert_eq!((done.state, done.result, done.error), (JobState::Completed, Some(json!(42)), None), "{call}");
    }
}

#[tokio::test]
async fn a_script_that_asked_for_it_reads_back_a_cut_write() {
    let source = "async function main() { try { await mcp('shell:a', 'write', {}, {onCut:'throw'}); return 'written'; } catch (error) { if (!String(error).startsWith('workflow_call_cut')) throw error; await herder('goal_list', {}).catch(() => {}); return 'read back'; } }";
    let done = after_a_cut(source).await;
    assert_eq!((done.state, done.result, done.error), (JobState::Completed, Some(json!("read back")), None));
}

#[tokio::test]
async fn a_cut_write_nobody_can_check_still_ends_the_run() {
    let done = after_a_cut("async function main() { try { await mcp('shell:a', 'write', {}); } catch {} return 42; }").await;
    assert_eq!((done.state, done.error.as_deref()), (JobState::Failed, Some(UNCONFIRMED_EXTERNAL_EFFECT)));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn native_exec_cut_by_restart_repeats_only_when_declared() {
    use crate::application::process_bindings::ProcessRuntimeConfig;
    use crate::process::{
        capture_process, CompletionReason, CompletionReceipt, ExecutionState, ExecutionStore,
    };
    use native_policy::{NativeExecConfig, NativeExecPolicy};

    for repeat in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let runtime: ProcessRuntimeConfig = serde_json::from_value(json!({
            "version":1,"node_ref":"test-node","worker":std::env::current_exe().unwrap(),
            "execution_root":directory.path().join("processes"),"administrators":["owner"],
            "resources":{"storage_id":"test","authority_node":"test-node","root":directory.path().join("resources"),"schema":"v1","route":{"type":"local"}}
        })).unwrap();
        let config: NativeExecConfig = serde_json::from_value(json!({
            "enabled":true,"uid":unsafe{libc::geteuid()},"gid":unsafe{libc::getegid()},
            "allowed_cwds":[workspace],"default_cwd":workspace,"isolation":{"kind":"trusted_user"}
        }))
        .unwrap();
        let port = Arc::new(FakeChild(Arc::new(AtomicUsize::new(0))));
        let open = || {
            let policy = NativeExecPolicy::new(
                config.clone(),
                "owner",
                "test-node",
                "test-instance",
                "test-generation",
                &runtime,
                vec![directory.path().join("owner.db")],
            )
            .unwrap();
            let store = ExecutionStore::open(&runtime.execution_root, &runtime.node_ref).unwrap();
            let executor = Arc::new(NativeExec::new(
                store,
                runtime.worker.clone(),
                policy,
                principal(),
                "test-instance".into(),
            ));
            let Ok(app) = Arc::try_unwrap(hosted(directory.path(), port.clone())) else {
                panic!("fixture owns its engine");
            };
            (app.with_native_exec(executor.clone()), executor)
        };
        let (app, executor) = open();
        let options = if repeat {
            json!({"argv":["/bin/true"],"onCut":"repeat"})
        } else {
            json!({"argv":["/bin/true"]})
        };
        let script =
            format!("async function main() {{ return (await exec({options})).exitCode; }}");
        let (run, source) = immediate_fixture(&app, "native-cut", &script);
        app.jobs
            .update(&run.id, |job| {
                let metadata = job.metadata.as_mut().unwrap();
                metadata["owner_principal"] = json!("owner");
                metadata["owner_instance_id"] = json!("test-instance");
                metadata["native_exec_policy"] = json!(executor.policy_generation());
            })
            .unwrap();
        app.advance_with_cursor(run.id.clone(), source, Journal::new(), None)
            .await;
        let waiting = app.jobs.get(&run.id).unwrap().unwrap();
        assert_eq!(waiting.state, JobState::Waiting);
        let original = waiting.result.unwrap()["dispatch"]["0:exec"]["nativeExec"]["executionId"]
            .as_str()
            .expect("first attempt is prepared")
            .to_owned();
        let store = ExecutionStore::from_existing_root(&runtime.execution_root).unwrap();
        let mut lost = store.load_record(&original).unwrap();
        let mut gone = capture_process(std::process::id(), "test-node").unwrap();
        gone.start_ticks += 1;
        lost.state = ExecutionState::Running;
        lost.started_at_unix_ms = Some(lost.created_at_unix_ms);
        lost.worker = Some(gone.clone());
        // The supervisor can disappear before recording the root identity.
        lost.process = (!repeat).then_some(gone);
        store.save_record(&lost).unwrap();
        drop((app, executor));

        let (app, _) = open();
        if repeat {
            app.tick();
            let replacement = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let saved = app.jobs.get(&run.id).unwrap().unwrap();
                    assert!(!saved.state.terminal(), "{saved:?}");
                    if let Some(id) = saved
                        .result
                        .as_ref()
                        .and_then(|result| {
                            result["dispatch"]["0:exec"]["nativeExec"]["executionId"].as_str()
                        })
                        .filter(|id| *id != original.as_str())
                    {
                        break id.to_owned();
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("restart must durably prepare the replacement");
            let mut record = store.load_record(&replacement).unwrap();
            assert_eq!(record.state, ExecutionState::Prepared);
            let execution = store.execution_directory(&replacement).unwrap();
            let receipt = CompletionReceipt {
                execution_ref: replacement,
                node_ref: record.node_ref.clone(),
                reason: CompletionReason::Exited,
                started_at_unix_ms: None,
                finished_at_unix_ms: record.created_at_unix_ms,
                exit_code: Some(0),
                signal: None,
                descendant_failure: false,
                tree_complete: true,
                process_may_be_running: false,
                evidence_source: "test".into(),
                stdout_path: execution.join("stdout.log"),
                stderr_path: execution.join("stderr.log"),
                detail: None,
                io_result: None,
            };
            store.finish(&mut record, receipt).unwrap();
        }

        let finished = terminal_with_ticks(&app, &run.id).await;
        if repeat {
            assert_eq!(
                finished.metadata.as_ref().unwrap()["dispatch"]["0:exec"]["cutExec"]["executionId"],
                original
            );
            assert_eq!(
                (finished.state, finished.result, finished.error),
                (JobState::Completed, Some(json!(0)), None)
            );
        } else {
            assert_eq!(finished.state, JobState::Failed);
            assert!(finished.error.as_deref().is_some_and(
                |error| error.contains("original execution outcome cannot be confirmed")
            ));
        }
        assert!(store.load_record(&original).unwrap().receipt.is_none());
    }
}
struct GoalItem {
    item: std::sync::Mutex<Value>,
    writes: AtomicUsize,
}

impl ApplicationPort for GoalItem {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let catalog::Request::Coordination { name, .. } = request else { return None };
            match name {
                "goal_list" => Some(CallToolResult::structured(json!({"item": self.item.lock().unwrap().clone()}))),
                "goal_set" => {
                    self.writes.fetch_add(1, Ordering::SeqCst);
                    Some(CallToolResult::structured(json!({"changed": true})))
                }
                _ => None,
            }
        })
    }
}

/// A run cut inside `goal_set` with an id: the item saved with the intent (if any), the item at the restart.
/// Returns the finished run and how many writes the restarted herder made.
async fn goal_set_cut(saved: Option<Value>, now: Value) -> (JobRecord, usize) {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(FakeChild(Arc::new(AtomicUsize::new(0))));
    let app = hosted(directory.path(), child.clone());
    let source = "async function main() { await herder('goal_set', {topic:'t', id:'i', me:'m', state:'active'}); return 'done'; }";
    let (run, compiled) = immediate_fixture(&app, "goal-set-cut", source);
    let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else { panic!("goal_set must suspend") };
    let journal = Journal::from([(
        pending[0].key.clone(),
        JournalValue::Err { ok: false, error: UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 1, issued_rev: 0 },
    )]);
    let mut result = json!({"source":compiled,"journal":journal,"pending":pending,"dispatch":{}});
    if let Some(item) = saved {
        result["goal_set_before"] = json!({ pending[0].key.clone(): item });
    }
    app.jobs.update(&run.id, |job| job.result = Some(result)).unwrap();
    drop(app);
    let reads = Arc::new(GoalItem { item: std::sync::Mutex::new(now), writes: AtomicUsize::new(0) });
    let restarted = hosted(directory.path(), child);
    let _ = restarted.host.as_ref().unwrap().reads.set(reads.clone());
    let done = terminal_with_ticks(&restarted, &run.id).await;
    (done, reads.writes.load(Ordering::SeqCst))
}

#[tokio::test]
async fn a_cut_goal_set_with_an_id_is_written_once_after_a_restart() {
    let open = json!({"id":"i","state":"open"});
    let written = json!({"id":"i","state":"active"});
    let theirs = json!({"id":"i","state":"blocked"});
    for (saved, now, writes, why) in [
        (Some(open.clone()), open.clone(), 1, "unchanged since the intent: written now"),
        (Some(open.clone()), written, 0, "already written: not again"),
        (Some(open.clone()), theirs, 0, "a newer change by somebody else survives"),
    ] {
        let (done, made) = goal_set_cut(saved, now).await;
        assert_eq!((done.state, done.result, made), (JobState::Completed, Some(json!("done")), writes), "{why}");
    }
}

#[tokio::test]
async fn a_cut_goal_set_without_a_saved_item_still_ends_the_run() {
    let (done, made) = goal_set_cut(None, json!({"id":"i","state":"open"})).await;
    assert_eq!((done.state, done.error.as_deref(), made), (JobState::Failed, Some(UNCONFIRMED_EXTERNAL_EFFECT), 0));
}
