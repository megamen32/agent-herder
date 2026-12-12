use super::{
    ApplicationFuture, ApplicationPort, Caller, ConnectionIdentity, NativeWaitRoute, PrincipalId,
    VerifiedPrincipal, call_waits_and_process, catalog, merge_process_rules, merge_process_status,
    native_wait_route,
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::sync::Mutex;

fn identity() -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("private-owner".into()),
        }),
        None,
    )
}

fn get(reference: &str) -> catalog::Request {
    catalog::Request::Automation(catalog::Automation::Get {
        rule_ref: reference.into(),
    })
}

fn list() -> catalog::Request {
    catalog::Request::Automation(catalog::Automation::List {
        session_ref: None,
        cursor: None,
    })
}

fn wait_status() -> catalog::Request {
    catalog::Request::Automation(catalog::Automation::WaitStatus {
        harness: "codex".into(),
        native_session_id: "native-thread".into(),
        node_ref: Some("node".into()),
    })
}

#[test]
fn routing_preserves_canonical_authority_and_selects_process_contributions() {
    let base = CallToolResult::structured(json!({"complete":true}));
    let denied = CallToolResult::structured_error(json!({"code":"owner_profile_mismatch"}));
    for (request, observed, configured, expected) in [
        (
            get("process-rule:one"),
            None,
            true,
            NativeWaitRoute::TryProcess,
        ),
        (
            get("wait-rule:one"),
            Some(&base),
            true,
            NativeWaitRoute::ReturnBase,
        ),
        (
            wait_status(),
            Some(&denied),
            true,
            NativeWaitRoute::ReturnBase,
        ),
        (list(), Some(&base), true, NativeWaitRoute::MergeProcessList),
        (
            wait_status(),
            Some(&base),
            true,
            NativeWaitRoute::MergeProcessStatus,
        ),
        (wait_status(), None, true, NativeWaitRoute::ReturnBase),
        (list(), None, true, NativeWaitRoute::ReturnBase),
        (list(), Some(&base), false, NativeWaitRoute::ReturnBase),
        (
            get("process-rule:one"),
            None,
            false,
            NativeWaitRoute::ReturnBase,
        ),
    ] {
        assert_eq!(native_wait_route(&request, observed, configured), expected);
    }
}

#[test]
fn process_wait_status_cannot_omit_the_configured_process_contribution() {
    let base = CallToolResult::structured(json!({
        "complete":true,"configured":true,"blocked":false,
        "sessionRefs":[],"ruleRefs":[],"reason":"no_canonical_wait",
    }));
    assert_eq!(merge_process_status(base, None).is_error, Some(true));
}

#[test]
fn process_list_is_complete_only_with_a_valid_complete_contribution() {
    let base = || {
        CallToolResult::structured(json!({
            "rules":[{"rule_ref":"wait-rule:timer","kind":"timer"}], "complete":true,
        }))
    };
    let process = |complete| {
        CallToolResult::structured(json!({
            "rules":[{"rule_ref":"process-rule:build","kind":"process_completion"}], "complete":complete,
        }))
    };
    for complete in [true, false] {
        let result = merge_process_rules(base(), Some(process(complete)));
        let value = result.structured_content.unwrap();
        assert_eq!(value["rules"].as_array().unwrap().len(), 2);
        assert_eq!(value["complete"], complete);
        assert!(value.get("process_gauges").is_some());
    }
    let incomplete = CallToolResult::structured(json!({"rules":[],"complete":false}));
    assert_eq!(
        merge_process_rules(incomplete, Some(process(true)))
            .structured_content
            .unwrap()["complete"],
        false
    );
    for extra in [
        None,
        Some(CallToolResult::structured(
            json!({"rules":[],"complete":"unknown"}),
        )),
        Some(CallToolResult::structured(
            json!({"rules":[{"kind":"timer"}],"complete":true}),
        )),
        Some(CallToolResult::structured_error(
            json!({"code":"unauthorized"}),
        )),
    ] {
        assert_eq!(merge_process_rules(base(), extra).is_error, Some(true));
    }
}

struct RecordingPort {
    reply: Option<Value>,
    error: bool,
    calls: Mutex<Vec<(String, catalog::Request)>>,
}
impl RecordingPort {
    fn new(reply: Option<Value>, error: bool) -> Self {
        Self {
            reply,
            error,
            calls: Mutex::new(Vec::new()),
        }
    }
}
impl ApplicationPort for RecordingPort {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let Caller::Principal(principal) = identity.caller() else {
                panic!("lost authenticated principal")
            };
            self.calls
                .lock()
                .unwrap()
                .push((principal.id.0.clone(), request));
            self.reply.clone().map(|value| {
                if self.error {
                    CallToolResult::structured_error(value)
                } else {
                    CallToolResult::structured(value)
                }
            })
        })
    }
}

#[tokio::test]
async fn process_controls_reach_existing_port_with_unchanged_identity_and_request() {
    let owner = identity();
    let requests = [
        get("process-rule:build"),
        catalog::Request::Automation(catalog::Automation::Pause {
            rule_ref: "process-rule:build".into(),
            revision: 7,
        }),
        catalog::Request::Automation(catalog::Automation::ReconcileProcess {
            rule_ref: "process-rule:build".into(),
        }),
    ];
    for request in requests {
        let waits = RecordingPort::new(None, false);
        let process = RecordingPort::new(Some(json!({"handled":"process"})), false);
        let expected = request.clone();
        let result = call_waits_and_process(&owner, request, &waits, Some(&process))
            .await
            .unwrap();
        assert_eq!(result.structured_content.unwrap()["handled"], "process");
        assert_eq!(
            *waits.calls.lock().unwrap(),
            vec![("private-owner".into(), expected.clone())]
        );
        assert_eq!(
            *process.calls.lock().unwrap(),
            vec![("private-owner".into(), expected)]
        );
    }
}

#[tokio::test]
async fn handled_wait_rules_and_authorization_errors_do_not_fall_through() {
    let owner = identity();
    for (request, error) in [(get("wait-rule:timer"), false), (wait_status(), true)] {
        let waits = RecordingPort::new(Some(json!({"source":"canonical-waits"})), error);
        let process = RecordingPort::new(Some(json!({"handled":"process"})), false);
        let result = call_waits_and_process(&owner, request, &waits, Some(&process))
            .await
            .unwrap();
        assert_eq!(
            result.structured_content.unwrap()["source"],
            "canonical-waits"
        );
        assert!(process.calls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn native_wait_status_includes_process_block_and_rejects_incomplete_proof() {
    let owner = identity();
    for complete in [true, false] {
        let waits = RecordingPort::new(
            Some(json!({
                "complete":true,"configured":true,"blocked":false,
                "sessionRefs":["session:one"],"ruleRefs":[],"reason":"no_canonical_wait",
            })),
            false,
        );
        let process = RecordingPort::new(
            Some(json!({
                "complete":complete,"configured":true,"blocked":true,
                "sessionRefs":["session:one"],"ruleRefs":["process-rule:build"],"reason":"canonical_wait_active",
            })),
            false,
        );
        let result = call_waits_and_process(&owner, wait_status(), &waits, Some(&process))
            .await
            .unwrap();
        if complete {
            let value = result.structured_content.unwrap();
            assert_eq!(value["blocked"], true);
            assert_eq!(value["ruleRefs"], json!(["process-rule:build"]));
        } else {
            assert_eq!(result.is_error, Some(true));
        }
    }
}
