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
                app.poll_delivery_receipt(&job.id, "", &Journal::new(), &call, &dispatch, 0);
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

#[tokio::test]
async fn nonretryable_admitted_failure_cannot_resend_on_same_run_resume_after_reopen() {
    for with_receipt in [false,true] {
        let dir=tempfile::tempdir().unwrap();
        let sends=Arc::new(AtomicUsize::new(0));
        let receipts=Arc::new(AtomicUsize::new(0));
        let child=Arc::new(FailedChild{sends:sends.clone(),receipts:receipts.clone(),with_receipt});
        let app=hosted(dir.path(),child.clone());
        let source="async function main() { return await ask('fixture', {route:[{harness:'opencode',model:'fixture'}]}); }";
        let job=app.jobs.start("workflow","failed-turn-resume-fixture",None).unwrap();
        app.jobs.update(&job.id,|job|{
            job.state=JobState::Running;
            job.metadata=Some(json!({"source":source,"journal":{},"dispatch":{},"args":null}));
        }).unwrap();
        app.advance(job.id.clone(),source.into(),Journal::new()).await;
        let failed=terminal_with_ticks(&app,&job.id).await;
        assert_eq!(failed.state,JobState::Failed,"{failed:?}");
        assert_eq!(sends.load(Ordering::SeqCst),1);
        assert!(failed.metadata.as_ref().unwrap()["dispatch"].as_object().unwrap().values().any(|entry|entry["non_retryable_admission"]==true));
        assert!(failed.metadata.as_ref().unwrap()["non_retryable_admissions"].as_object().unwrap().values().any(|entry|
            entry["non_retryable_admission"]==true && entry["refusal"]["reason"]=="exact synthetic turn reason"));
        // Clear only the older dispatch snapshot in this synthetic fixture;
        // the pinned host evidence is independent of it and survives reopen.
        app.jobs.update(&job.id,|job|{
            job.metadata.as_mut().unwrap()["dispatch"]=json!({});
            job.result.as_mut().unwrap()["dispatch"]=json!({});
        }).unwrap();
        drop(app);
        let reopened=hosted(dir.path(),child);
        let resumed=reopened.resume_run(&job.id,catalog::WorkflowResumeSource::Same,&[]).await;
        if resumed.is_ok() {
            let _=terminal_with_ticks(&reopened,&job.id).await;
        }
        assert_eq!(sends.load(Ordering::SeqCst),1,"same run replayed admitted input");
        assert_eq!(resumed.unwrap_err(),"workflow_resume_non_retryable_admission");
    }
}

#[test]
fn older_host_dispatch_is_guarded_but_arbitrary_completed_guest_output_is_not() {
    let failure=FailedChild{sends:Arc::new(AtomicUsize::new(0)),receipts:Arc::new(AtomicUsize::new(0)),with_receipt:false}.failure();
    let mut entry=json!({"delivery_key":"fixture-delivery"});
    assert!(crate::workflows::ask_accepted::record_terminal_admission(&mut entry,&failure));
    let host_snapshot=json!({"source":"fixture","journal":{},"pending":[],"dispatch":{"key":entry}});
    let mut job=JobRecord{id:"fixture".into(),kind:"workflow".into(),request_key:"fixture".into(),state:JobState::Failed,
        created_at_ms:1,updated_at_ms:2,owner_session_id:None,progress:0,status_message:None,result:Some(host_snapshot.clone()),metadata:Some(json!({"dispatch":{}})),error:None};
    assert!(crate::workflows::ask_accepted::resume_has_nonretryable_admission(&job));
    job.state=JobState::Cancelled;
    assert!(crate::workflows::ask_accepted::resume_has_nonretryable_admission(&job));
    job.state=JobState::Completed;
    assert!(!crate::workflows::ask_accepted::resume_has_nonretryable_admission(&job),"guest output is not host evidence");
    job.metadata=Some(json!({"dispatch":host_snapshot["dispatch"]}));
    assert!(crate::workflows::ask_accepted::resume_has_nonretryable_admission(&job));
}

struct StopOnFailedAdmission {
    binding: OnceLock<(Arc<JobRegistry>, String)>,
    child: FailedChild,
    drift: &'static str,
    stops: AtomicUsize,
}
impl ApplicationPort for StopOnFailedAdmission {
    fn call<'a>(&'a self, identity: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            match &request {
                catalog::Request::Deliver(catalog::Deliver::Session { .. } | catalog::Deliver::Receipt { .. }) => {
                    let (jobs,id)=self.binding.get().unwrap();
                    jobs.cancel(id).unwrap();
                    jobs.update(id,|job|{
                        let result=job.result.as_mut().unwrap();
                        match self.drift {
                            "generation"=>result["generations"]["0:agent.ask"]=json!(2),
                            "revision"=>result["pending"][0]["issued_rev"]=json!(2),
                            "key"=>result["dispatch"]["0:agent.ask"]["delivery_key"]=json!("other-key"),
                            _=>{},
                        }
                    }).unwrap();
                    self.child.call(identity,request).await
                }
                catalog::Request::Stop(_) => {
                    self.stops.fetch_add(1,Ordering::SeqCst);
                    Some(CallToolResult::structured(json!({"outcome":"confirmed"})))
                }
                _=>self.child.call(identity,request).await,
            }
        })
    }
}

#[tokio::test]
async fn cancelling_during_failed_turn_keeps_exact_admission_without_continuation() {
    for (lookup,drift) in [(false,"none"),(true,"none"),(false,"generation"),(true,"generation"),
        (false,"revision"),(true,"revision"),(true,"key")] {
        let dir=tempfile::tempdir().unwrap();
        let sends=Arc::new(AtomicUsize::new(0));
        let receipts=Arc::new(AtomicUsize::new(0));
        let child=Arc::new(StopOnFailedAdmission{binding:OnceLock::new(),
            child:FailedChild{sends:sends.clone(),receipts:receipts.clone(),with_receipt:true},drift,stops:AtomicUsize::new(0)});
        let app=hosted(dir.path(),child.clone());
        let job=app.jobs.start("workflow","cancel-failed-turn",None).unwrap();
        child.binding.set((app.jobs.clone(),job.id.clone())).ok().unwrap();
        let call=PendingCall{key:"0:agent.ask".into(),kind:"agent.ask".into(),args:json!({"prompt":"fixture","mutating":false}),issued_rev:1};
        let key=format!("{}:{}:g1",job.id,call.key);
        let dispatch=json!({"session_ref":"fixture-worker","native_session_id":"fixture-native","delivery_key":key,"dispatched":lookup,"awaiting_receipt":lookup});
        app.jobs.update(&job.id,|job|{
            job.state=JobState::Waiting;
            job.result=Some(json!({"pending":[&call],"dispatch":{(&call.key):dispatch.clone()},"generations":{(&call.key):1},"journal":{}}));
        }).unwrap();
        if lookup {
            app.poll_delivery_receipt(&job.id,"",&Journal::new(),&call,&dispatch,1);
            tokio::time::timeout(std::time::Duration::from_secs(3),async {
                loop {
                    if app.inflight.lock().unwrap().is_empty(){break;}
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
        } else {
            app.dispatch_agent(job.id.clone(),String::new(),Journal::new(),call.clone(),Arc::clone(app.host.as_ref().unwrap())).await;
        }
        let stopped=app.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(stopped.state,JobState::Cancelling);
        assert_eq!(stopped.result.as_ref().unwrap()["journal"],json!({}));
        let marker=&stopped.metadata.as_ref().unwrap_or(&Value::Null)["non_retryable_admissions"][&call.key];
        if drift=="none" {
            assert_eq!(marker["non_retryable_admission"],true,"lookup={lookup}");
            assert_eq!(marker["refusal"]["reason"],"exact synthetic turn reason");
            assert_eq!(marker["delivery_key"],key);
            assert_eq!(marker["admission_issued_rev"],1);
        } else {
            assert!(marker.is_null(),"stale {drift} was attributed to current pending call");
        }
        app.cancel(&job.id);
        let finished=terminal(&app,&job.id).await;
        assert_eq!(finished.state,JobState::Cancelled);
        assert_eq!(child.stops.load(Ordering::SeqCst),1);
        if drift=="none" {
            assert_eq!(finished.metadata.as_ref().unwrap()["non_retryable_admissions"][&call.key]["refusal"]["reason"],"exact synthetic turn reason");
            drop(app);
            let reopened=hosted(dir.path(),child.clone());
            assert_eq!(reopened.resume_run(&job.id,catalog::WorkflowResumeSource::Same,&[]).await.unwrap_err(),"workflow_resume_non_retryable_admission");
        }
        assert_eq!(sends.load(Ordering::SeqCst),usize::from(!lookup));
        assert_eq!(receipts.load(Ordering::SeqCst),usize::from(lookup));
    }
}
