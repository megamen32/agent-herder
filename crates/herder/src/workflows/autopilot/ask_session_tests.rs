//! An autopilot ask is delivered to its role session: the guest passes `session` to `agent.ask`,
//! and dispatch sends the prompt to that session with mode `queue` and creates no child session.
//! The pure target choice is in `workflows::ask_target`.
use super::{
    ask_delivery,
    ask_queue::{Ask, Role},
    ask_run::{self, ASK_SOURCE, ASK_WORKFLOW},
    production_edges::run_request_key,
};
use crate::auth::identity::{PrincipalId, VerifiedPrincipal};
use crate::mcp::catalog;
use crate::workflows::*;
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock};

const ROLE: &str = "session:658205bab6d4f8df9448eb1a0a302521";

/// Records every request the host sends (create or deliver) and answers with a fixed outcome.
struct Port {
    log: Arc<Mutex<Vec<Value>>>,
    refuse: bool,
}

impl ApplicationPort for Port {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let record = match &request {
                catalog::Request::Create(_) => json!({"kind": "create"}),
                catalog::Request::Deliver(catalog::Deliver::Session {
                    session_ref,
                    message,
                    mode,
                    ..
                }) => json!({
                    "kind": "deliver",
                    "session_ref": session_ref,
                    "queue": *mode == catalog::DeliveryMode::Queue,
                    "message": message,
                }),
                _ => json!({"kind": "other"}),
            };
            self.log.lock().expect("log is not poisoned").push(record);
            Some(if self.refuse {
                // The production shape: `delivery_refused` with the actionable reason in `reason`.
                CallToolResult::structured_error(
                    json!({"code": "delivery_refused", "effect": "none", "reason": "mode_requires_idle"}),
                )
            } else {
                CallToolResult::structured(json!({"outcome": "confirmed"}))
            })
        })
    }
}

struct Quiet;

impl WorkflowCompletionReader for Quiet {
    fn completion(&self, _: &str, _: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
        Ok(None)
    }
}

fn identity() -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("owner".into()),
        }),
        None,
    )
}

fn application(
    directory: &std::path::Path,
    refuse: bool,
    log: Arc<Mutex<Vec<Value>>>,
) -> Arc<WorkflowApplication> {
    let port: Arc<dyn ApplicationPort> = Arc::new(Port { log, refuse });
    Arc::new(
        WorkflowApplication::open(&directory.join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: identity(),
                create: port.clone(),
                create_resolver: None,
                deliver: port,
                mcp: RelayLink::off(RelayOffReason::NoPin),
                callback: None,
                reader: Arc::new(Quiet),
                instance_ref: "test-instance".into(),
                cwd: directory.to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            }),
    )
}

/// Admits the ask as its run would be, takes the `agent.ask` the guest suspends on, and dispatches it.
async fn dispatch_ask(application: &WorkflowApplication, ask: &Ask) -> Value {
    let args = ask_run::ask_args(ask, 1);
    let job = application
        .jobs
        .start(
            "workflow",
            run_request_key(ASK_WORKFLOW, &ask_run::run_key(&ask.key, 1)),
            None,
        )
        .unwrap();
    let source = compile_workflow(ASK_SOURCE).unwrap();
    let StepResult::Suspended(pending) = run_step(&source, &Journal::new(), &args) else {
        panic!("the autopilot ask source must suspend on agent.ask");
    };
    let call = pending[0].clone();
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.metadata = Some(json!({"args": args}));
            job.result = Some(json!({"pending": [call.clone()], "dispatch": {}, "journal": {}}));
        })
        .unwrap();
    let host = application.host.as_ref().unwrap().clone();
    application
        .dispatch_agent(job.id.clone(), source, Journal::new(), call, host)
        .await;
    application
        .jobs
        .get(&job.id)
        .unwrap()
        .unwrap()
        .result
        .unwrap()
}

fn ask(key: &str, session: &str) -> Ask {
    Ask {
        key: key.into(),
        session: session.into(),
        role: Role::Summarizer,
        prompt: "summarize the chat".into(),
    }
}

#[tokio::test]
async fn autopilot_ask_is_queued_into_the_role_session_and_no_child_is_created() {
    let directory = tempfile::tempdir().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let application = application(directory.path(), false, log.clone());
    let result = dispatch_ask(&application, &ask("ask-1", ROLE)).await;
    assert_eq!(
        *log.lock().unwrap(),
        vec![json!({
            "kind": "deliver",
            "session_ref": ROLE,
            "queue": true,
            "message": "summarize the chat",
        })],
    );
    assert!(result["dispatch"]["0:agent.ask"]["refusal"].is_null());
}

#[tokio::test]
async fn autopilot_ask_refused_by_the_role_session_is_recorded_as_not_sent_without_a_child() {
    let directory = tempfile::tempdir().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let application = application(directory.path(), true, log.clone());
    let result = dispatch_ask(&application, &ask("ask-2", ROLE)).await;
    let sent = log.lock().unwrap();
    assert_eq!(
        sent.len(),
        1,
        "one delivery to the role session, no create and no resend: {sent:?}"
    );
    assert_eq!(sent[0]["kind"], "deliver");
    assert_eq!(sent[0]["session_ref"], ROLE);
    let refusal = json!({"code": "delivery_refused", "effect": "none", "reason": "mode_requires_idle"});
    assert_eq!(result["dispatch"]["0:agent.ask"]["refusal"], refusal);
    assert_eq!(ask_delivery::refusal_of(&ask_delivery::dispatches_of(&result)), refusal);
    assert_eq!(
        ask_delivery::delivery_of(ask_run::Phase::Ended, &ask_delivery::dispatches_of(&result)),
        ask_delivery::Delivery::NotSent,
    );
}

#[tokio::test]
async fn autopilot_ask_retry_admitted_in_the_same_run_drops_the_earlier_refusal() {
    let directory = tempfile::tempdir().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let application = application(directory.path(), true, log.clone());
    let args = ask_run::ask_args(&ask("ask-4", ROLE), 1);
    let source = compile_workflow(ASK_SOURCE).unwrap();
    let StepResult::Suspended(pending) = run_step(&source, &Journal::new(), &args) else {
        panic!("the autopilot ask source must suspend on agent.ask");
    };
    // The run waits on its `agent.ask` with one earlier delivery refused and not sent.
    let refused = json!({"dispatched": false, "refusal": {"code": "delivery_refused", "effect": "none", "reason": "mode_requires_idle"}});
    let job = application.jobs.start("workflow", run_request_key(ASK_WORKFLOW, &ask_run::run_key("ask-4", 1)), None).unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.metadata = Some(json!({"args": args}));
            job.result = Some(json!({"pending": [pending[0].clone()], "dispatch": {"0:agent.ask": refused}, "journal": {}}));
        })
        .unwrap();
    let run_id = job.id.clone();
    // A later delivery of the same run is admitted: its outcome is not known until it is recorded,
    // so the earlier refusal must not still read as "not sent" while it is in flight.
    assert!(application.record_dispatch_attempt(&run_id, &pending[0], json!({"lane": "retry"})));
    let retried = application.jobs.get(&run_id).unwrap().unwrap().result.unwrap();
    assert!(retried["dispatch"]["0:agent.ask"]["refusal"].is_null());
    assert_eq!(
        ask_delivery::delivery_of(ask_run::Phase::Ended, &ask_delivery::dispatches_of(&retried)),
        ask_delivery::Delivery::Unknown,
    );
}

#[test]
fn autopilot_ask_source_forwards_the_session_only_when_given() {
    let args = ask_run::ask_args(&ask("ask-3", ROLE), 1);
    let source = compile_workflow(ASK_SOURCE).unwrap();
    let StepResult::Suspended(pending) = run_step(&source, &Journal::new(), &args) else {
        panic!("expected the ask to suspend");
    };
    assert_eq!(pending[0].args["session"], ROLE);
    assert_eq!(pending[0].args["prompt"], "summarize the chat");

    let plain = "async function main() { return await ask('x'); }";
    let plain = compile_workflow(plain).unwrap();
    let StepResult::Suspended(pending) = run_step(&plain, &Journal::new(), &Value::Null) else {
        panic!("expected the plain ask to suspend");
    };
    assert!(
        pending[0].args.get("session").is_none(),
        "{:?}",
        pending[0].args
    );
}
