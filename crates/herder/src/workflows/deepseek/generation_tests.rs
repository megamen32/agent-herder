use super::*;
use crate::auth::identity::{PrincipalId, VerifiedPrincipal};

#[derive(Default)]
struct IdentityRecorder(Mutex<Vec<String>>);

impl ApplicationPort for IdentityRecorder {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            match request {
                catalog::Request::Create(catalog::Create::Named { name, .. }) => {
                    self.0.lock().unwrap().push(name);
                    Some(CallToolResult::structured(json!({"session_ref":"fixture-session"})))
                }
                catalog::Request::Deliver(catalog::Deliver::Session { request_key, .. }) => {
                    self.0.lock().unwrap().push(request_key);
                    Some(CallToolResult::structured(json!({"outcome":"confirmed"})))
                }
                _ => panic!("unexpected synthetic request"),
            }
        })
    }
}

struct NoRead;
impl WorkflowCompletionReader for NoRead {
    fn completion(&self, _: &str, _: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
        panic!("this identity fixture never reads a provider")
    }
}

#[tokio::test]
async fn deepseek_explicit_generation_changes_only_new_identity() {
    // No global fleet port, scheduler, guest, provider, or tool executor.
    assert!(FLEET.get().is_none());
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let recorder = Arc::new(IdentityRecorder::default());
    let make = || WorkflowApplication::open(&database).unwrap().with_host(WorkflowHost {
        identity: ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("fixture".into()) }), None),
        create: recorder.clone(),
        create_resolver: None,
        deliver: recorder.clone(),
        mcp: RelayLink::off(RelayOffReason::NoPin),
        callback: None,
        reader: Arc::new(NoRead),
        instance_ref: "deepseek-test".into(),
        cwd: directory.path().to_string_lossy().into_owned(),
        reads: OnceLock::new(),
    });
    let application = make();
    let job = application.jobs.start("workflow", "generation-fixture", None).unwrap();
    let call = PendingCall { key: "0:agent.ask".into(), kind: "agent.ask".into(), args: json!({}), issued_rev: 0 };
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Waiting;
        job.metadata = Some(json!({"generations":{"0:agent.ask":0}}));
        job.result = Some(json!({"generations":{"0:agent.ask":0},"dispatch":{}}));
    }).unwrap();

    async fn record_identity(app: &WorkflowApplication, id: &str, call: &PendingCall) {
        assert!(FLEET.get().is_none());
        let session = app.create_deepseek_session(id, call).await.unwrap();
        app.send_deepseek(id, call, &session, "fixture", 1).await.unwrap();
        app.send_deepseek(id, call, &session, "fixture", 2).await.unwrap();
    }

    record_identity(&application, &job.id, &call).await;
    let legacy = std::mem::take(&mut *recorder.0.lock().unwrap());
    assert_eq!(legacy, [
        format!("wf_{}_0_agent.ask_deepseek", job.id),
        format!("workflow:{}:0:agent.ask:deepseek-round-1", job.id),
        format!("workflow:{}:0:agent.ask:deepseek-round-2", job.id),
    ]);
    drop(application);
    let application = make();
    // Observe the same identity after reopening the local fixture. No actual
    // workflow resume or dispatch occurs; the mock only captures strings.
    record_identity(&application, &job.id, &call).await;
    assert_eq!(std::mem::take(&mut *recorder.0.lock().unwrap()), legacy);

    // Model only the already-persisted explicit rerun generation, never
    // execute rerun or alter admission. The old identity is not rewritten.
    application.jobs.update(&job.id, |job| {
        job.metadata.as_mut().unwrap()["generations"]["0:agent.ask"] = json!(1);
        job.result = Some(json!({"generations":{"0:agent.ask":1},"dispatch":{}}));
    }).unwrap();
    record_identity(&application, &job.id, &call).await;
    let next = std::mem::take(&mut *recorder.0.lock().unwrap());
    assert_eq!(next.len(), legacy.len());
    for (new, old) in next.iter().zip(&legacy) {
        assert_ne!(new, old, "an explicit generation must not inherit the previous identity");
    }
}
