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
    let application = WorkflowApplication::open(&database).unwrap().with_host(WorkflowHost {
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
    let job = application.jobs.start("workflow", "generation-fixture", None).unwrap();
    let call = PendingCall { key: "0:agent.ask".into(), kind: "agent.ask".into(), args: json!({}), issued_rev: 0 };
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Waiting;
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
    // A rerun admitted by a binary that did not name generations: its chat may exist under the old name.
    application.jobs.update(&job.id, |job| {
        job.result = Some(json!({"generations":{"0:agent.ask":1},"dispatch":{}}));
    }).unwrap();
    record_identity(&application, &job.id, &call).await;
    assert_eq!(std::mem::take(&mut *recorder.0.lock().unwrap()), legacy);

    application.jobs.update(&job.id, |job| {
        job.metadata = Some(json!({"named_generations":{"0:agent.ask":2}}));
    }).unwrap();
    // The run goes on: a suspended step writes its result and metadata anew before the new chat is made.
    let (result, metadata) = application.snapshot(
        &job.id, "fixture", &Journal::default(), &[], &Value::Null, Some((std::slice::from_ref(&call), None)), None);
    assert!(application.record(&job.id, JobState::Waiting, None, Some(result), metadata));
    record_identity(&application, &job.id, &call).await;
    let next = std::mem::take(&mut *recorder.0.lock().unwrap());
    assert_eq!(next, [format!("{}_g2", legacy[0]), format!("{}:g2", legacy[1]), format!("{}:g2", legacy[2])]);
}
