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
