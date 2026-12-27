use super::*;

pub(super) struct CountingDeliver(pub(super) Arc<AtomicUsize>, pub(super) Option<std::time::Duration>);

impl ApplicationPort for CountingDeliver {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        _: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            if let Some(delay) = self.1 {
                tokio::time::sleep(delay).await;
            }
            Some(CallToolResult::structured(json!({"outcome": "confirmed"})))
        })
    }
}

pub(super) struct NoCompletion;

pub(super) struct SlowCompletion;

pub(super) struct HeldCompletion(pub(super) Arc<AtomicBool>, pub(super) Arc<AtomicBool>);

impl WorkflowCompletionReader for HeldCompletion {
    fn completion(
        &self,
        _: &str,
        _: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        self.0.store(true, Ordering::SeqCst);
        while !self.1.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(Some(WorkflowCompletion {
            message_id: "old".into(),
            text: "late".into(),
        }))
    }
}

impl WorkflowCompletionReader for SlowCompletion {
    fn completion(
        &self,
        _: &str,
        _: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        std::thread::sleep(Duration::from_millis(500));
        Ok(None)
    }
}

impl WorkflowCompletionReader for NoCompletion {
    fn completion(
        &self,
        _: &str,
        _: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        Ok(None)
    }
}

pub(super) struct SequenceCompletion(pub(super) Arc<Mutex<std::collections::VecDeque<String>>>);

impl WorkflowCompletionReader for SequenceCompletion {
    fn completion(
        &self,
        _: &str,
        _: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        Ok(self
            .0
            .lock()
            .expect("sequence completion is not poisoned")
            .pop_front()
            .map(|text| WorkflowCompletion {
                message_id: text.clone(),
                text,
            }))
    }
}

pub(super) struct CursorAwareCompletion(pub(super) Arc<Mutex<Vec<Option<String>>>>);

impl WorkflowCompletionReader for CursorAwareCompletion {
    fn completion(
        &self,
        _: &str,
        last_message_id: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        self.0
            .lock()
            .expect("cursor-aware completion is not poisoned")
            .push(last_message_id.map(str::to_owned));
        let (message_id, text) = match last_message_id {
            None => ("answer-1", r#"{"wrong":true}"#),
            Some("answer-1") => ("answer-2", r#"{"ok":true}"#),
            _ => return Ok(None),
        };
        Ok(Some(WorkflowCompletion {
            message_id: message_id.into(),
            text: text.into(),
        }))
    }
}

pub(super) struct FakeChild(pub(super) Arc<AtomicUsize>);

impl ApplicationPort for FakeChild {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            let result = match request {
                catalog::Request::Create(catalog::Create::Named { .. }) => {
                    json!({"session_ref":"child-session","native_session_id":"child-native"})
                }
                catalog::Request::Deliver(catalog::Deliver::Session {
                    request_key,
                    expected_turn,
                    ..
                }) => {
                    if request_key.ends_with(":idle") {
                        assert_eq!(expected_turn.as_deref(), Some("turn-1"));
                        json!({"outcome":"confirmed","native_receipt_id":"probe-turn"})
                    } else {
                        json!({"outcome":"confirmed"})
                    }
                }
                _ => json!({"outcome":"confirmed"}),
            };
            Some(CallToolResult::structured(result))
        })
    }
}

pub(super) struct RecordingChild(pub(super) Arc<Mutex<Vec<Value>>>);

impl ApplicationPort for RecordingChild {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            match request {
                catalog::Request::Create(catalog::Create::Named {
                    model,
                    reasoning_effort,
                    ..
                }) => self
                    .0
                    .lock()
                    .expect("recording child is not poisoned")
                    .push(json!({"kind":"create","model":model,"effort":reasoning_effort})),
                catalog::Request::Deliver(catalog::Deliver::Session {
                    settings,
                    session_ref,
                    request_key,
                    ..
                }) => self
                    .0
                    .lock()
                    .expect("recording child is not poisoned")
                    .push(json!({
                        "kind":"deliver",
                        "session_ref":session_ref,
                        "request_key":request_key,
                        "effort":settings.and_then(|settings| settings.reasoning_effort)
                    })),
                _ => {}
            }
            Some(CallToolResult::structured(json!({
                "session_ref":"recorded-session",
                "native_session_id":"recorded-native",
                "outcome":"confirmed"
            })))
        })
    }
}

pub(super) struct RefusingSchemaCorrectionChild(pub(super) Arc<Mutex<Vec<Value>>>);

impl ApplicationPort for RefusingSchemaCorrectionChild {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            match request {
                catalog::Request::Create(catalog::Create::Named { model, .. }) => {
                    self.0
                        .lock()
                        .expect("refusing child is not poisoned")
                        .push(json!({"kind":"create","model":model}));
                    Some(CallToolResult::structured(json!({
                        "session_ref":"refusing-session",
                        "native_session_id":"refusing-native"
                    })))
                }
                catalog::Request::Deliver(catalog::Deliver::Session {
                    request_key, ..
                }) => {
                    let refuses_correction = request_key.ends_with(":schema:1");
                    self.0
                        .lock()
                        .expect("refusing child is not poisoned")
                        .push(json!({"kind":"deliver","request_key":request_key}));
                    if refuses_correction {
                        Some(CallToolResult::structured_error(json!({
                            "code":"delivery_refused",
                            "effect":"none"
                        })))
                    } else {
                        Some(CallToolResult::structured(json!({
                            "outcome":"confirmed"
                        })))
                    }
                }
                _ => Some(CallToolResult::structured(json!({"outcome":"confirmed"}))),
            }
        })
    }
}

pub(super) struct QuestionFixtureState {
    pub(super) requests: Vec<Value>,
    pub(super) reads: BTreeMap<String, (bool, bool)>,
    pub(super) leader_verdicts: std::collections::VecDeque<String>,
    pub(super) child_question: String,
    pub(super) child_final: String,
}

/// Scripted leader and child sessions with recorded deliveries.
pub(super) struct QuestionFixture(pub(super) Mutex<QuestionFixtureState>);

impl QuestionFixture {
    pub(super) fn new(leader_verdicts: &[&str], child_question: &str, child_final: &str) -> Arc<Self> {
        Arc::new(Self(Mutex::new(QuestionFixtureState {
            requests: Vec::new(),
            reads: BTreeMap::new(),
            leader_verdicts: leader_verdicts
                .iter()
                .map(|verdict| (*verdict).to_owned())
                .collect(),
            child_question: child_question.to_owned(),
            child_final: child_final.to_owned(),
        })))
    }
    pub(super) fn requests(&self) -> Vec<Value> {
        self.0.lock().unwrap().requests.clone()
    }
}

impl ApplicationPort for QuestionFixture {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let mut state = self.0.lock().unwrap();
            match request {
                catalog::Request::Create(catalog::Create::Named { name, .. }) => {
                    state.requests.push(json!({"kind": "create", "name": name}));
                    Some(CallToolResult::structured(json!({
                        "session_ref": format!("{name}-session"),
                        "native_session_id": format!("{name}-native"),
                    })))
                }
                catalog::Request::Deliver(catalog::Deliver::Session {
                    session_ref,
                    request_key,
                    message,
                    ..
                }) => {
                    if request_key.starts_with("wf-answer:") {
                        if let Some(read) = state.reads.get_mut(&fixture_key(&session_ref)) {
                            read.1 = true;
                        }
                    }
                    state.requests.push(json!({
                        "kind": "deliver",
                        "session_ref": session_ref,
                        "request_key": request_key,
                        "message": message,
                    }));
                    let receipt = format!("turn-{}", state.requests.len());
                    Some(CallToolResult::structured(json!({
                        "outcome": "confirmed",
                        "native_receipt_id": receipt,
                    })))
                }
                _ => Some(CallToolResult::structured(json!({"outcome": "confirmed"}))),
            }
        })
    }
}

impl WorkflowCompletionReader for QuestionFixture {
    fn completion(
        &self,
        native: &str,
        _: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        let mut state = self.0.lock().unwrap();
        if native.contains("leader") {
            return Ok(state
                .leader_verdicts
                .pop_front()
                .map(|text| WorkflowCompletion {
                    message_id: format!("leader-{}", state.requests.len()),
                    text,
                }));
        }
        let read = state
            .reads
            .entry(fixture_key(native))
            .or_insert((false, false));
        if !read.0 {
            read.0 = true;
            return Ok(Some(WorkflowCompletion {
                message_id: "child-question".into(),
                text: state.child_question.clone(),
            }));
        }
        if read.1 {
            return Ok(Some(WorkflowCompletion {
                message_id: format!("child-final-{}", fixture_key(native)),
                text: state.child_final.clone(),
            }));
        }
        Ok(None)
    }
}

/// Answers shaped like the live `sessions list` and `session status` of herder.
pub(super) struct FakeReads;

impl ApplicationPort for FakeReads {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let now = unix_ms() as i64;
            let hour = 3_600_000;
            match request {
                catalog::Request::Coordination { name: "mailbox_post" | "mailbox_join", .. } => Some(CallToolResult::structured(json!({"seq":1}))),
                catalog::Request::Sessions(catalog::Sessions::List { .. }) => {
                    let row = |session_ref: &str, title: &str| json!({"session_ref": session_ref, "title": title, "model": "m", "lastActivity": null});
                    Some(CallToolResult::structured(json!({
                        "complete": true,
                        "sessions": [
                            row("session:stuck", "Stuck"),
                            row("session:fresh", "Fresh"),
                            row("session:failed", "Failed"),
                            row("session:answered", "Answered"),
                            row("session:silent", "Silent"),
                            row("session:idle", "Never started"),
                            row("session:closed", "Closed")
                        ]
                    })))
                }
                catalog::Request::Session(catalog::Session::Status { session_ref, .. }) => {
                    let status = |status: &str,
                                  ago: i64,
                                  assistant: Option<&str>,
                                  failure: Value| {
                        Some(CallToolResult::structured(json!({
                            "status": status,
                            "event": status,
                            "lastActivityAt": now - ago,
                            "finishedAt": if status == "running" { Value::Null } else { json!(now) },
                            "assistant": assistant,
                            "failure": failure,
                            "model": "m",
                            "counts": {"errors": 0, "messages": 3, "toolCalls": 5}
                        })))
                    };
                    match session_ref.as_str() {
                        "session:stuck" => {
                            status("running", 2 * hour, Some("working"), Value::Null)
                        }
                        "session:fresh" => {
                            status("running", 60_000, Some("working"), Value::Null)
                        }
                        "session:failed" => status(
                            "completed",
                            hour,
                            Some("partial"),
                            json!({"code": "provider_error"}),
                        ),
                        "session:answered" => {
                            status("completed", hour, Some("done"), Value::Null)
                        }
                        "session:silent" => status("completed", hour, None, Value::Null),
                        // Created but never given a turn: not a session that ended.
                        "session:idle" => status("notLoaded", 0, None, Value::Null),
                        "session:closed" => Some(CallToolResult::structured_error(
                            json!({"code": "unauthorized", "host": "node"}),
                        )),
                        other => panic!("unexpected status read {other}"),
                    }
                }
                catalog::Request::Search(catalog::Search::Search { .. }) => {
                    Some(CallToolResult::structured(json!({"hits":[]})))
                }
                other => panic!("unexpected read {other:?}"),
            }
        })
    }
}

#[derive(Default)]
pub(super) struct RetryingChild(pub(super) Mutex<Vec<Value>>, pub(super) Duration, pub(super) bool);

impl ApplicationPort for RetryingChild {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if matches!(request, catalog::Request::Create(_)) && !self.1.is_zero() {
                tokio::time::sleep(self.1).await;
            }
            let mut events = self.0.lock().unwrap();
            let result = match request {
                catalog::Request::Create(catalog::Create::Named { model, cwd, .. }) => {
                    let count = events
                        .iter()
                        .filter(|event| event["op"] == "create")
                        .count();
                    events.push(json!({"op":"create","model":model,"cwd":cwd}));
                    json!({"session_ref":format!("child-{count}"),"native_session_id":format!("native-{count}")})
                }
                catalog::Request::Deliver(catalog::Deliver::Session {
                    session_ref,
                    message,
                    request_key,
                    ..
                }) => {
                    let busy = self.2 && !events.iter().any(|event| event["op"] == "deliver");
                    let prior: Vec<_> = events.iter().filter(|event| event["op"] == "deliver"
                        && event["ref"] == session_ref).filter_map(|event| event["key"].as_str()).collect();
                    let index = prior.iter().position(|key| *key == request_key).unwrap_or(prior.len());
                    let turn = if index == 0 { "fixture-turn".to_owned() } else { format!("fixture-turn-{index}") };
                    events.push(json!({"op":"deliver","ref":session_ref,"text":message,"key":request_key}));
                    if busy {
                        return Some(CallToolResult::structured_error(json!(
                            crate::error::Diagnostic::scope_busy()
                        )));
                    }
                    json!({"outcome":"confirmed","native_receipt_id":turn})
                }
                catalog::Request::Stop(catalog::Stop::Stop { session_ref, .. }) => {
                    events.push(json!({"op":"stop","ref":session_ref}));
                    json!({"native_interrupt":"acknowledged"})
                }
                _ => return None,
            };
            Some(CallToolResult::structured(result))
        })
    }
}

pub(super) struct RetryObservation {
    pub(super) events: Arc<RetryingChild>,
    pub(super) error: &'static str,
    pub(super) terminal: bool,
}

impl WorkflowCompletionReader for RetryObservation {
    fn completion(
        &self,
        native: &str,
        _: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        self.observe(native, None, None).outcome
    }

    fn observe(&self, native: &str, turn: Option<&str>, _: Option<&str>) -> AskObservation {
        let mut events = self.events.0.lock().unwrap();
        // A terminal result belongs to a turn, not to the first read of the fake.
        // A transient transport timeout, unlike a terminal error, can clear on the next read.
        let prior = events.iter().find(|event| event["op"] == "observe");
        let first = prior.is_none() || (self.terminal && prior.is_some_and(|event|
            event["native"] == native && event["turn"] == json!(turn)));
        events.push(json!({"op":"observe","native":native,"turn":turn}));
        AskObservation {
            native_question: None,
            activity: Some(if first { "failed" } else { "completed" }.into()),
            last_assistant: Some("left a commit".into()),
            terminal_turn: !first || self.terminal,
            read_error: (first && !self.terminal).then_some(WorkflowReadError::Timeout),
            outcome: if first && !self.terminal {
                Ok(None)
            } else if first {
                Err(self.error.into())
            } else {
                Ok(Some(WorkflowCompletion {
                    message_id: "final".into(),
                    text: "done".into(),
                }))
            },
        }
    }
}
