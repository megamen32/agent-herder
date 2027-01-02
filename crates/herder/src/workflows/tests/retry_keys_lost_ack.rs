use super::*;

#[test]
fn mutating_ask_disables_timeout_retry_and_fallback() {
    let source = "async function main() { return await ask('write', {mutating: true, route: [{ model: 'first', retries: 4, timeoutMs: 1 }, { model: 'second' }]}); }";
    let StepResult::Suspended(pending) = run_step(source, &Journal::new(), &Value::Null) else {
        panic!("expected a first dispatch");
    };
    assert_eq!(pending[0].args["mutating"], true);
    assert_eq!(pending[0].args["timeout_ms"], Value::Null);
    let mut journal = Journal::new();
    journal.insert(
        pending[0].key.clone(),
        JournalValue::Err {
            ok: false,
            error: r#"workflow_ask:{"action":"retry","error":"unknown"}"#.into(),
            rev: 0,
            issued_rev: 0,
        },
    );
    assert!(matches!(
        run_step(source, &journal, &Value::Null),
        StepResult::Failed(_)
    ));
}

#[test]
fn workflow_parallel_ask_retry_keys_survive_replay_order() {
    let source = "async function main() { return await Promise.all([ask('A'), ask('B')]); }";
    let failure = JournalValue::Err {
        ok: false,
        error: r#"workflow_ask:{"action":"retry","error":"503"}"#.into(),
        rev: 0,
        issued_rev: 0,
    };
    let mut journal = Journal::new();
    journal.insert("1:agent.ask".into(), failure.clone());
    let StepResult::Suspended(pending) = run_step(source, &journal, &Value::Null) else {
        panic!("B should retry while A is pending");
    };
    let retry = pending
        .iter()
        .find(|call| call.args["prompt"] == "B")
        .unwrap();
    journal.insert(
        retry.key.clone(),
        JournalValue::Ok {
            ok: true,
            value: json!("B done"),
            rev: 0,
            issued_rev: 0,
        },
    );
    journal.insert("0:agent.ask".into(), failure);
    let StepResult::Suspended(pending) = run_step(source, &journal, &Value::Null) else {
        panic!("A must not consume B's answer");
    };
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].args["prompt"], "A");
    journal.insert(
        pending[0].key.clone(),
        JournalValue::Ok {
            ok: true,
            value: json!("A done"),
            rev: 0,
            issued_rev: 0,
        },
    );
    assert_eq!(
        run_step(source, &journal, &Value::Null),
        StepResult::Completed(json!(["A done", "B done"]))
    );
    let legacy = "async function main() { return await ask('A'); }";
    let StepResult::Suspended(legacy_pending) = run_step_with_ask_keys(
        legacy,
        &Journal::from([("0:agent.ask".into(), journal["0:agent.ask"].clone())]),
        &Value::Null,
        false,
    ) else {
        panic!("a legacy retry should remain pending");
    };
    assert_eq!(legacy_pending[0].key, "1:agent.ask");
}

#[tokio::test]
async fn workflow_remote_message_cursor_falls_back_only_if_unsupported() {
    for code in ["unsupported_cursor", "unauthorized"] {
        let calls = Mutex::new(Vec::new());
        let (messages, cursor_refused) = read_remote_workflow_messages(
            |request| {
                let catalog::Request::Session(catalog::Session::Messages { cursor, .. }) =
                    request
                else {
                    unreachable!()
                };
                let mut calls = calls.lock().unwrap();
                let response = if cursor.is_some() {
                    json!({"code":code})
                } else {
                    json!({"messages":[]})
                };
                calls.push(cursor);
                std::future::ready(response)
            },
            "child",
            "workflow-turn:original".into(),
            true,
        )
        .await;
        let mut expected = vec![Some("workflow-turn:original".into())];
        if code == "unsupported_cursor" {
            expected.push(None);
            assert!(cursor_refused);
            assert_eq!(messages, json!({"messages":[]}));
        } else {
            assert!(!cursor_refused);
            assert_eq!(messages["code"], "unauthorized");
        }
        assert_eq!(calls.into_inner().unwrap(), expected);
    }
}

#[test]
fn workflow_retry_idle_clock_uses_last_activity() {
    let call = PendingCall {
        key: "0:agent.ask".into(),
        kind: "agent.ask".into(),
        args: json!({"timeout_ms": 1000}),
        issued_rev: 0,
    };
    let dispatch = json!({
        "dispatched_at": unix_ms().saturating_sub(2000),
        "last_activity_at": unix_ms()
    });
    assert_eq!(ask_timeout(&call, &dispatch), None);
    let mut capped = call;
    capped.args["max_ms"] = json!(1500);
    assert!(
        ask_timeout(&capped, &dispatch)
            .unwrap()
            .starts_with("wall clock")
    );
}

#[tokio::test]
async fn workflow_idle_events_postpone_timeout_and_silence_steers_once() {
    let directory = tempfile::tempdir().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let application = hosted(directory.path(), Arc::new(FakeChild(requests.clone())));
    let source =
        "async function main() { return await ask('work', { timeoutMs: 1000, retries: 0 }); }";
    let StepResult::Suspended(pending) = run_step(source, &Journal::new(), &Value::Null) else {
        panic!("ask should suspend");
    };
    let call = &pending[0];
    let job = application
        .jobs
        .start("workflow", "idle-observation", None)
        .unwrap();
    let dispatch = json!({
        "dispatched": true, "dispatched_at": 1, "last_activity_at": 1,
        "session_ref": "child-session", "native_session_id": "child-native", "turn_id": "turn-1"
    });
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Waiting;
        job.result = Some(json!({
            "source":source, "pending":pending, "journal":{}, "dispatch":{&call.key:dispatch}
        }));
    }).unwrap();
    let read_dispatch = || {
        application
            .jobs
            .get(&job.id)
            .unwrap()
            .unwrap()
            .result
            .unwrap()["dispatch"][&call.key]
            .clone()
    };
    let age_dispatch = || {
        application
            .jobs
            .update(&job.id, |job| {
                job.result.as_mut().unwrap()["dispatch"][&call.key]["last_activity_at"] =
                    json!(1);
            })
            .unwrap()
    };
    for status in ["inProgress", "completed"] {
        age_dispatch();
        let turn = json!({"turns":[{"id":"turn-1","status":"inProgress","items":[
            {"type":"commandExecution","id":"tool","status":status}
        ]}]});
        let observed = codex_ask_observation(&turn, Some("turn-1"), None);
        application.record_ask_activity(&job.id, &call.key, &read_dispatch(), &observed);
        application.tick();
        assert!(read_dispatch()["idle_probe"].is_null());
    }
    age_dispatch();
    wait_for_dispatch(&application, &job.id, "idle_probe").await;
    assert_eq!(read_dispatch()["idle_probe"], true);
    age_dispatch();
    let done = terminal_with_ticks(&application, &job.id).await;
    assert_eq!(done.state, JobState::Failed);
    assert!(done.error.unwrap().contains("idle timeout"));
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

struct LostAckChild {
    idle: bool,
    missing_receipt: bool,
    history: Mutex<BTreeMap<String, String>>,
}

impl ApplicationPort for LostAckChild {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            match request {
                catalog::Request::Create(catalog::Create::Named { .. }) => {
                    Some(CallToolResult::structured(json!({
                        "session_ref":"child-session","native_session_id":"child-native"
                    })))
                }
                catalog::Request::Deliver(catalog::Deliver::Session {
                    request_key, ..
                }) => {
                    let lost = !self.idle || request_key.ends_with(":idle");
                    assert!(
                        self.history
                            .lock()
                            .unwrap()
                            .insert(request_key, "recovered".into())
                            .is_none()
                    );
                    Some(if lost {
                        let code = if self.idle {
                            "owner_response_timeout"
                        } else {
                            "outcome_unknown"
                        };
                        CallToolResult::structured_error(
                            json!({"code":code,"effect":"unknown"}),
                        )
                    } else {
                        CallToolResult::structured(
                            json!({"outcome":"confirmed","native_receipt_id":"recovered"}),
                        )
                    })
                }
                catalog::Request::Deliver(catalog::Deliver::Receipt {
                    request_key,
                    reconcile,
                    ..
                }) => {
                    assert!(reconcile);
                    let history = self.history.lock().unwrap();
                    Some(CallToolResult::structured(
                        match history.get(&request_key).filter(|_| !self.missing_receipt) {
                            Some(native_id) => {
                                json!({"state":"confirmed","native_receipt":{"native_id":native_id}})
                            }
                            None => json!({"found":false}),
                        },
                    ))
                }
                _ => panic!("unexpected request: {request:?}"),
            }
        })
    }
}

impl WorkflowCompletionReader for LostAckChild {
    fn completion(
        &self,
        _: &str,
        _: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        unreachable!("workflow must observe the bound native turn")
    }

    fn observe(&self, _: &str, turn: Option<&str>, _: Option<&str>) -> AskObservation {
        let probe_sent = !self.idle
            || self
                .history
                .lock()
                .unwrap()
                .keys()
                .any(|key| key.ends_with(":idle"));
        AskObservation {
            outcome: Ok((turn == Some("recovered") && probe_sent).then(|| {
                WorkflowCompletion {
                    message_id: "final".into(),
                    text: "original work completed".into(),
                }
            })),
            ..AskObservation::default()
        }
    }
}

async fn lost_ack_case(idle: bool) {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(LostAckChild {
        idle,
        missing_receipt: false,
        history: Mutex::default(),
    });
    let mut application = hosted(directory.path(), child.clone());
    Arc::get_mut(
        Arc::get_mut(&mut application)
            .unwrap()
            .host
            .as_mut()
            .unwrap(),
    )
    .unwrap()
    .reader = child.clone();
    let run = application.start_run(
        "lost-ack".into(),
        "async function main() { return await ask('work', { timeoutMs: 1000, maxMs: 5000 }); }".into(),
        Value::Null,
    ).unwrap();
    wait_for_dispatch(&application, &run.id, "dispatched").await;
    if idle {
        application
            .jobs
            .update(&run.id, |job| {
                job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["last_activity_at"] =
                    json!(1);
            })
            .unwrap();
    }
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(
        done.result,
        Some(json!("original work completed")),
        "{done:?}"
    );
    let history = child.history.lock().unwrap();
    assert_eq!(history.len(), if idle { 2 } else { 1 });
    let request_key = format!(
        "{}:0:agent.ask{}",
        run.id,
        if idle { ":idle" } else { ":g0" }
    );
    assert_eq!(history[&request_key], "recovered");
}

#[tokio::test]
async fn workflow_reconciles_original_delivery_before_polling_receipt() {
    lost_ack_case(false).await;
}

#[tokio::test]
async fn workflow_reconciles_idle_probe_without_switching_turns() {
    lost_ack_case(true).await;
}

#[tokio::test]
async fn workflow_missing_original_receipt_expires_without_resending() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(LostAckChild {
        idle: false,
        missing_receipt: true,
        history: Mutex::default(),
    });
    let application = hosted(directory.path(), child.clone());
    let run = application
        .start_run(
            "missing-receipt".into(),
            "async function main() { return await ask('work', { retries: 2 }); }".into(),
            Value::Null,
        )
        .unwrap();
    wait_for_dispatch(&application, &run.id, "awaiting_receipt").await;
    application
        .jobs
        .update(&run.id, |job| {
            job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["dispatched_at"] = json!(1);
        })
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.state, JobState::Failed);
    assert!(done.error.unwrap().contains("delivery outcome unknown"));
    assert_eq!(child.history.lock().unwrap().len(), 1);
}

/// Seen live 30.12: on a busy server the first look at a receipt came after its deadline. Nobody asked for
/// it, and eight workers that went on and finished were called lost.
#[tokio::test]
async fn a_receipt_is_looked_for_once_even_after_its_deadline() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(LostAckChild { idle: false, missing_receipt: false, history: Mutex::default() });
    let mut application = hosted(directory.path(), child.clone());
    Arc::get_mut(Arc::get_mut(&mut application).unwrap().host.as_mut().unwrap()).unwrap().reader = child.clone();
    let run = application
        .start_run("late-look".into(), "async function main() { return await ask('work', { retries: 2 }); }".into(), Value::Null)
        .unwrap();
    wait_for_dispatch(&application, &run.id, "awaiting_receipt").await;
    application
        .jobs
        .update(&run.id, |job| {
            job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["dispatched_at"] = json!(1);
        })
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.result, Some(json!("original work completed")), "{done:?}");
}

#[tokio::test]
async fn workflow_missing_idle_receipt_cannot_hide_or_replace_original_answer() {
    for receipt in [None, Some("unrelated-turn")] {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(LostAckChild {
            idle: true,
            missing_receipt: false,
            history: Mutex::default(),
        });
        let mut application = hosted(directory.path(), child.clone());
        Arc::get_mut(
            Arc::get_mut(&mut application)
                .unwrap()
                .host
                .as_mut()
                .unwrap(),
        )
        .unwrap()
        .reader = child.clone();
        let run = application
            .start_run(
                "orphaned-probe".into(),
                "async function main() { return await ask('work'); }".into(),
                Value::Null,
            )
            .unwrap();
        wait_for_dispatch(&application, &run.id, "dispatched").await;
        let key = format!("{}:0:agent.ask:idle", run.id);
        child
            .history
            .lock()
            .unwrap()
            .insert("previous:idle".into(), "recovered".into());
        if let Some(turn) = receipt {
            child
                .history
                .lock()
                .unwrap()
                .insert(key.clone(), turn.into());
        }
        application
            .jobs
            .update(&run.id, |job| {
                let dispatch = &mut job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"];
                dispatch["turn_id"] = json!("recovered");
                dispatch["idle_probe"] = json!(true);
                dispatch["idle_delivery_key"] = json!(key);
            })
            .unwrap();
        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(
            done.result,
            Some(json!("original work completed")),
            "{done:?}"
        );
        assert_eq!(
            child.history.lock().unwrap().len(),
            if receipt.is_some() { 3 } else { 2 }
        );
    }
}

const SESSION: &str = "session:11111111111111111111111111111111";
const LATEST: &str = "Показаны последние сообщения. Прежний API не предоставляет курсор для проверки полноты истории.";

fn schema() -> Value {
    json!({"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]})
}

fn wire_prompt() -> String {
    format!("continue\n\nAnswer with ONLY one JSON object matching this schema: {}", schema())
}

#[derive(Default)]
struct TranscriptState {
    rows: Vec<Value>,
    sent: Vec<(String,String)>,
    baseline_reads: usize,
    later_reads: usize,
    receipt_looks: usize,
    stops: usize,
    goal_answers: Vec<Value>,
    letters: usize,
}

#[derive(Clone, Copy, Debug)]
enum EvidenceCase { Unique, LateRead, Duplicate, MissingAnchor, ReadError, WrongSchema, PendingAnswer }

struct MissingReceiptChat {
    state: Mutex<TranscriptState>,
    case: EvidenceCase,
}

impl ApplicationPort for MissingReceiptChat {
    fn call<'a>(
        &'a self, _: &'a ConnectionIdentity, request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            match request {
                catalog::Request::Create(catalog::Create::Named { .. }) if matches!(self.case, EvidenceCase::LateRead) =>
                    Some(CallToolResult::structured(json!({"session_ref":SESSION,"native_session_id":"fake-opencode"}))),
                catalog::Request::Coordination { name: "goal_list", .. } if matches!(self.case, EvidenceCase::LateRead) =>
                    Some(CallToolResult::structured(json!({"start":[{
                        "id":"late", "topic":"plan", "me":"herder-hands-job", "prompt":"do it",
                        "route":[{"instance":"test-instance","harness":"opencode","model":"test-model"}]
                    }], "held":[]}))),
                catalog::Request::Coordination { name: "goal_set", arguments } if matches!(self.case, EvidenceCase::LateRead) => {
                    // A lost answer at the final attempt would write the filer.
                    if let Some(answer) = arguments.get("answer") {
                        let mut state = self.state.lock().unwrap();
                        state.goal_answers.push(answer.clone());
                        state.letters += usize::from(answer["outcome"] == "lost");
                    }
                    Some(CallToolResult::structured(json!({"changed":true})))
                }
                catalog::Request::Coordination { name: "mailbox_post", .. } if matches!(self.case, EvidenceCase::LateRead) => {
                    self.state.lock().unwrap().letters += 1;
                    Some(CallToolResult::structured(json!({"seq":1})))
                }
                catalog::Request::Deliver(catalog::Deliver::Session {
                    session_ref, message, request_key, ..
                }) => {
                    assert_eq!(session_ref, SESSION);
                    let mut state = self.state.lock().unwrap();
                    state.sent.push((request_key, message.clone()));
                    // The provider accepted the actual transformed prompt, but the
                    // owner's receipt is lost. Old identical prompt/answer remain.
                    let sent = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
                        unix_ms().saturating_add(1) as i64
                    ).unwrap().to_rfc3339();
                    let answered = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
                        unix_ms().saturating_add(2) as i64
                    ).unwrap().to_rfc3339();
                    if matches!(self.case, EvidenceCase::MissingAnchor) { state.rows.clear(); }
                    state.rows.push(json!({"role":"user","id":"new-prompt","text":message,"timestamp":sent}));
                    if !matches!(self.case, EvidenceCase::PendingAnswer | EvidenceCase::LateRead) {
                        let answer = if matches!(self.case, EvidenceCase::WrongSchema) { "{\"ok\":\"bad\"}" } else { "{\"ok\":true}" };
                        state.rows.push(json!({"role":"assistant","id":"new-answer","text":answer,
                            "timestamp":answered,"endTurn":true,"completionStatus":"finished_successfully"}));
                    }
                    if matches!(self.case, EvidenceCase::Duplicate) {
                        state.rows.push(json!({"role":"user","id":"another-prompt","text":message,"timestamp":answered}));
                    }
                    Some(CallToolResult::structured_error(json!({"code":"outcome_unknown","effect":"unknown"})))
                }
                catalog::Request::Deliver(catalog::Deliver::Receipt { session_ref, reconcile, .. }) => {
                    assert_eq!(session_ref, SESSION);
                    assert!(reconcile);
                    if matches!(self.case, EvidenceCase::LateRead) {
                        let first = {
                            let mut state = self.state.lock().unwrap();
                            state.receipt_looks += 1;
                            state.receipt_looks == 1
                        };
                        if first {
                            tokio::time::sleep(std::time::Duration::from_millis(550)).await;
                        }
                    }
                    Some(CallToolResult::structured(json!({"found":false})))
                }
                catalog::Request::Session(catalog::Session::Messages { session_ref, cursor, .. }) => {
                    assert_eq!(session_ref, SESSION);
                    if cursor.is_some() {
                        return Some(CallToolResult::structured_error(json!({"code":"unsupported_cursor","effect":"none"})));
                    }
                    let mut state = self.state.lock().unwrap();
                    if state.sent.is_empty() {
                        state.baseline_reads += 1;
                    } else {
                        state.later_reads += 1;
                        if matches!(self.case, EvidenceCase::ReadError)
                            || matches!(self.case, EvidenceCase::LateRead) && state.later_reads == 1 {
                            return Some(CallToolResult::structured_error(json!({"code":"provider_unreachable"})));
                        }
                        if matches!(self.case, EvidenceCase::LateRead) && state.later_reads == 3 {
                            let answered = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(unix_ms() as i64)
                                .unwrap().to_rfc3339();
                            state.rows.push(json!({"role":"assistant","id":"new-answer","text":r#"{"outcome":"done","result":"the original worker finished","checked":"no_code"}"#,
                                "timestamp":answered,"phase":"stop","nativeParentMessageId":"new-prompt",
                                "endTurn":true,"completionStatus":"finished_successfully"}));
                        }
                    }
                    let ended = if state.sent.is_empty() || matches!(self.case, EvidenceCase::PendingAnswer | EvidenceCase::LateRead) { json!(["old-answer"]) } else { json!(["old-answer","new-answer"]) };
                    // The OpenCode reader can verify a whole short history. Other
                    // cases still exercise the legacy latest-window contract.
                    let complete = matches!(self.case, EvidenceCase::LateRead);
                    let limitations = if complete { json!([]) } else { json!([LATEST]) };
                    Some(CallToolResult::structured(json!({
                        "session_ref": SESSION, "requested_reference": SESSION,
                        "page":{"messages":state.rows,"ended_message_ids":ended,
                            "next_cursor":null,"complete":complete,"limitations":limitations}
                    })))
                }
                catalog::Request::Session(catalog::Session::Status { session_ref, .. }) => {
                    assert_eq!(session_ref, SESSION);
                    Some(CallToolResult::structured(if matches!(self.case, EvidenceCase::PendingAnswer) {
                        json!({"status":"running","turn":"running","status_authoritative":true})
                    } else { json!({"status":"idle","turn":"ended","turn_at_ms":unix_ms(),"status_authoritative":true}) }))
                }
                catalog::Request::Stop(_) => {
                    self.state.lock().unwrap().stops += 1;
                    Some(CallToolResult::structured_error(json!({"code":"unexpected_stop"})))
                }
                other => panic!("unexpected fixture request: {other:?}"),
            }
        })
    }
}

impl WorkflowCompletionReader for MissingReceiptChat {
    fn harness(&self) -> &str {
        if matches!(self.case, EvidenceCase::LateRead) { "opencode" } else { "chatgpt" }
    }
    fn completion(&self, _: &str, _: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
        panic!("an observed message receipt must use its generic answer window, not a native receipt")
    }
}

#[tokio::test]
async fn ask_recovers_unique_post_baseline_wire_prompt_without_resending() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(MissingReceiptChat {
        case: EvidenceCase::Unique,
        state: Mutex::new(TranscriptState {
            rows: vec![
                json!({"role":"user","id":"old-prompt","text":wire_prompt(),"timestamp":"2020-01-01T00:00:00Z"}),
                json!({"role":"assistant","id":"old-answer","text":"{\"ok\":false}","timestamp":"2020-01-01T00:00:01Z",
                    "endTurn":true,"completionStatus":"finished_successfully"}),
            ],
            ..Default::default()
        }),
    });
    let mut application = hosted(directory.path(), child.clone());
    Arc::get_mut(Arc::get_mut(&mut application).unwrap().host.as_mut().unwrap())
        .unwrap().reader = child.clone();
    application.attach_reads(child.clone());
    let run = application.start_run(
        "ask-uncertain-message".into(),
        format!("export default async function main() {{ return await ask('continue', {{session:'{SESSION}', route:[{{harness:'chatgpt'}}], schema:{}, maxMs:5000, retries:2}}); }}", schema()),
        Value::Null,
    ).unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    let state = child.state.lock().unwrap();
    assert_eq!(state.sent.len(), 1, "uncertain delivery is never replayed");
    assert_eq!(state.sent[0].1, wire_prompt(), "reconcile the actual transformed wire prompt");
    assert_eq!(done.result, Some(json!({"ok":true})),
        "{done:?}; sends={}, baseline_reads={}, later_reads={}",
        state.sent.len(), state.baseline_reads, state.later_reads);
    assert_eq!(state.baseline_reads, 1, "one baseline before this delivery");
    assert!(state.later_reads > 0, "read the prompt and answer after the lost receipt");
    let dispatch = &done.metadata.as_ref().unwrap()["dispatch"]["0:agent.ask"];
    assert!(dispatch["turn_id"].is_null(), "never manufacture a native receipt");
    assert_eq!(dispatch["observed_delivery"]["prompt_id"], "new-prompt");
}

/// Actual first delivery is accepted but receipt is missing. The first
/// post-send transcript lookup is temporarily unreadable, as on a loaded
/// provider. Receipt timeout must not wake the filer or lose the worker.
#[tokio::test]
async fn ask_keeps_worker_after_answered_missing_receipt_and_temporary_read_failure() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(MissingReceiptChat {
        case: EvidenceCase::LateRead,
        state: Mutex::new(TranscriptState::default()),
    });
    let mut application = hosted(directory.path(), child.clone());
    Arc::get_mut(Arc::get_mut(&mut application).unwrap().host.as_mut().unwrap())
        .unwrap().reader = child.clone();
    application.attach_reads(child.clone());
    let source = include_str!("../../../workflows/hand-out.ts").replace(
        "schema: SCHEMA, maxMs:",
        "schema: SCHEMA, timeoutMs: 500, maxMs:",
    );
    let run = application.start_run("late-receipt-worker-kept".into(), source, Value::Null).unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    let state = child.state.lock().unwrap();
    assert_eq!(state.sent.len(), 1, "the admitted task is never sent twice");
    assert_eq!(state.stops, 0, "no stop for an unproven native receipt");
    assert_eq!(state.baseline_reads, 1);
    assert!(state.later_reads >= 3, "read the prompt after the deadline, then wait for its own answer");
    assert_eq!(done.result, Some(json!([{"id":"late","outcome":"done"}])), "{done:?}");
    assert_eq!(state.goal_answers, [json!({"outcome":"done","result":"the original worker finished","again":0})]);
    assert_eq!(state.letters, 0);
}

#[path = "ask_uncertain_negative.rs"]
mod ask_uncertain_negative;
