use super::*;

struct FailedChild {
    sends: Arc<AtomicUsize>,
    receipts: Arc<AtomicUsize>,
    with_receipt: bool,
}
impl FailedChild {
    fn failure(&self) -> Value {
        json!({"code":"native_turn_failed","outcome":"turn_failed","admitted":true,"nonRetryable":true,
            "effect":"confirmed","retry":"forbidden","reason":"exact synthetic turn reason",
            "native_receipt_id":self.with_receipt.then_some("fixture-receipt")})
    }
}
impl ApplicationPort for FailedChild {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            Some(match request {
                catalog::Request::Deliver(catalog::Deliver::Session { .. }) => {
                    self.sends.fetch_add(1, Ordering::SeqCst);
                    CallToolResult::structured_error(self.failure())
                }
                catalog::Request::Deliver(catalog::Deliver::Receipt { .. }) => {
                    self.receipts.fetch_add(1, Ordering::SeqCst);
                    CallToolResult::structured(
                        json!({"found":true,"state":"confirmed","turn_failure":self.failure()}),
                    )
                }
                _ => CallToolResult::structured(
                    json!({"session_ref":"fixture-worker","address":{"native_session_id":"fixture-native"}}),
                ),
            })
        })
    }
}

#[tokio::test]
async fn failed_turn_dispatch_and_receipt_poll_are_terminal_and_never_resend() {
    for lookup in [false, true] {
        for with_receipt in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let sends = Arc::new(AtomicUsize::new(0));
            let receipts = Arc::new(AtomicUsize::new(0));
            let app = hosted(
                dir.path(),
                Arc::new(FailedChild {
                    sends: sends.clone(),
                    receipts: receipts.clone(),
                    with_receipt,
                }),
            );
            let job = app
                .jobs
                .start("workflow", "failed-turn-fixture", None)
                .unwrap();
            let call = PendingCall {
                key: "0:agent.ask".into(),
                kind: "agent.ask".into(),
                args: json!({"prompt":"fixture","mutating":false}),
                issued_rev: 0,
            };
            let dispatch = json!({"session_ref":"fixture-worker","native_session_id":"fixture-native","delivery_key":"fixture-key","dispatched":lookup,"awaiting_receipt":lookup});
            app.jobs
                .update(&job.id, |job| {
                    job.state = JobState::Waiting;
                    job.result = Some(
                        json!({"pending":[&call],"dispatch":{(call.key.clone()):dispatch.clone()}}),
                    );
                })
                .unwrap();
            if lookup {
                app.poll_delivery_receipt(&job.id, "", &Journal::new(), &call, &dispatch);
            } else {
                let host = Arc::clone(app.host.as_ref().unwrap());
                app.dispatch_agent(
                    job.id.clone(),
                    String::new(),
                    Journal::new(),
                    call.clone(),
                    host,
                )
                .await;
            }
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    let current = app.jobs.get(&job.id).unwrap().unwrap();
                    let entry = &current.result.as_ref().unwrap()["dispatch"][&call.key];
                    if entry["non_retryable_admission"] == true {
                        assert_eq!(entry["refusal"]["reason"], "exact synthetic turn reason");
                        assert_eq!(entry["refusal"]["effect"], "confirmed");
                        assert!(!crate::workflows::ask_accepted::may_resend(Some(entry)));
                        assert!(entry["next_at"].is_null());
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(sends.load(Ordering::SeqCst), usize::from(!lookup));
            assert_eq!(receipts.load(Ordering::SeqCst), usize::from(lookup));
        }
    }
}
