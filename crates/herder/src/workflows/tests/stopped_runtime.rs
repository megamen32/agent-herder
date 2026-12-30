use super::*;
use std::sync::Mutex;

struct GoalReadBack {
    item: Mutex<Value>,
    writes: AtomicUsize,
}

impl ApplicationPort for GoalReadBack {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let catalog::Request::Coordination { name, arguments } = request else {
                return None;
            };
            match name {
                "goal_list" => Some(CallToolResult::structured(
                    json!({"item": self.item.lock().unwrap().clone()}),
                )),
                "goal_set" => {
                    self.writes.fetch_add(1, Ordering::SeqCst);
                    Some(CallToolResult::structured(json!({"changed": true})))
                }
                _ => Some(CallToolResult::structured(json!({"arguments": arguments}))),
            }
        })
    }
}

fn attach_reads(app: &Arc<WorkflowApplication>, reads: Arc<GoalReadBack>) {
    let _ = app.host.as_ref().unwrap().reads.set(reads);
}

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
    assert_eq!(
        (after.state, after.result, after.error),
        (JobState::Completed, Some(json!(42)), None)
    );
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
        JournalValue::Err {
            ok: false,
            error: UNCONFIRMED_EXTERNAL_EFFECT.into(),
            rev: 1,
            issued_rev: 0,
        },
    )]);
    app.jobs
        .update(&run.id, |job| {
            job.result =
                Some(json!({"source":compiled,"journal":journal,"pending":pending,"dispatch":{}}));
        })
        .unwrap();
    drop(app);

    let restarted = hosted(directory.path(), child);
    let finished = terminal_with_ticks(&restarted, &run.id).await;
    assert_eq!(
        (finished.state, finished.result, finished.error),
        (JobState::Completed, Some(json!(42)), None)
    );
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
        JournalValue::Err {
            ok: false,
            error: UNCONFIRMED_EXTERNAL_EFFECT.into(),
            rev: 1,
            issued_rev: 0,
        },
    )]);
    app.jobs
        .update(&run.id, |job| {
            job.result =
                Some(json!({"source":compiled,"journal":journal,"pending":pending,"dispatch":{}}));
        })
        .unwrap();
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
        assert_eq!(
            (done.state, done.result, done.error),
            (JobState::Completed, Some(json!(42)), None),
            "{call}"
        );
    }
}

#[tokio::test]
async fn a_script_that_asked_for_it_reads_back_a_cut_write() {
    let source = "async function main() { try { await mcp('shell:a', 'write', {}, {onCut:'throw'}); return 'written'; } catch (error) { if (!String(error).startsWith('workflow_call_cut')) throw error; await herder('goal_list', {}).catch(() => {}); return 'read back'; } }";
    let done = after_a_cut(source).await;
    assert_eq!(
        (done.state, done.result, done.error),
        (JobState::Completed, Some(json!("read back")), None)
    );
}

#[tokio::test]
async fn a_cut_write_nobody_can_check_still_ends_the_run() {
    let done = after_a_cut(
        "async function main() { try { await mcp('shell:a', 'write', {}); } catch {} return 42; }",
    )
    .await;
    assert_eq!(
        (done.state, done.error.as_deref()),
        (JobState::Failed, Some(UNCONFIRMED_EXTERNAL_EFFECT))
    );
}

#[tokio::test]
async fn a_cut_goal_set_reads_back_and_preserves_a_newer_change() {
    let directory = tempfile::tempdir().unwrap();
    let before = json!({"id":"i","topic":"t","goal":{"state":"open","from":"m"}});
    let reads = Arc::new(GoalReadBack {
        item: Mutex::new(before.clone()),
        writes: AtomicUsize::new(0),
    });
    let app = hosted(
        directory.path(),
        Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))),
    );
    attach_reads(&app, Arc::clone(&reads));
    let source = "async function main() { await herder('goal_set', {topic:'t', id:'i', me:'m', state:'active'}); return 'done'; }";
    let (run, compiled) = immediate_fixture(&app, "goal-set-read-back", source);
    let StepResult::Suspended(mut pending) = run_step(&compiled, &Journal::new(), &Value::Null)
    else {
        panic!("goal_set must suspend")
    };
    pending[0].args["args"][cut_call::GOAL_SET_BEFORE] = before;
    let journal = Journal::from([(
        pending[0].key.clone(),
        JournalValue::Err {
            ok: false,
            error: UNCONFIRMED_EXTERNAL_EFFECT.into(),
            rev: 1,
            issued_rev: 0,
        },
    )]);
    app.jobs
        .update(&run.id, |job| {
            job.result =
                Some(json!({"source":compiled,"journal":journal,"pending":pending,"dispatch":{}}))
        })
        .unwrap();
    drop(app);
    let restarted = hosted(
        directory.path(),
        Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))),
    );
    attach_reads(&restarted, Arc::clone(&reads));
    let done = terminal_with_ticks(&restarted, &run.id).await;
    assert_eq!(
        (done.state, done.result),
        (JobState::Completed, Some(json!("done")))
    );
    assert_eq!(reads.writes.load(Ordering::SeqCst), 1);

    *reads.item.lock().unwrap() =
        json!({"id":"i","topic":"t","goal":{"state":"blocked","from":"other"}});
    let app = hosted(
        directory.path(),
        Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))),
    );
    attach_reads(&app, Arc::clone(&reads));
    let (run, compiled) = immediate_fixture(&app, "goal-set-newer", source);
    let StepResult::Suspended(mut pending) = run_step(&compiled, &Journal::new(), &Value::Null)
    else {
        panic!("goal_set must suspend")
    };
    pending[0].args["args"][cut_call::GOAL_SET_BEFORE] =
        json!({"id":"i","topic":"t","goal":{"state":"open","from":"m"}});
    let journal = Journal::from([(
        pending[0].key.clone(),
        JournalValue::Err {
            ok: false,
            error: UNCONFIRMED_EXTERNAL_EFFECT.into(),
            rev: 1,
            issued_rev: 0,
        },
    )]);
    app.jobs
        .update(&run.id, |job| {
            job.result =
                Some(json!({"source":compiled,"journal":journal,"pending":pending,"dispatch":{}}))
        })
        .unwrap();
    drop(app);
    let restarted = hosted(
        directory.path(),
        Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))),
    );
    attach_reads(&restarted, Arc::clone(&reads));
    let done = terminal_with_ticks(&restarted, &run.id).await;
    assert_eq!(
        (done.state, done.result),
        (JobState::Completed, Some(json!("done")))
    );
    assert_eq!(reads.writes.load(Ordering::SeqCst), 1);
    assert_eq!(reads.item.lock().unwrap()["goal"]["state"], "blocked");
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
