use super::*;
use serde_json::json;
use std::collections::VecDeque;

const WORKSPACE_ID: &str = "/w";

fn workspace() -> Value {
    json!({"workspacePath": WORKSPACE_ID, "workspaceIdentity": WORKSPACE_ID, "workspaceKey": WORKSPACE_ID})
}

fn ack(session: &str) -> Value {
    json!({"accepted": true, "sessionId": session, "turnId": "t1", "stateRevision": 3})
}

fn inactive(session: &str) -> Result<Value, ZcodeConnectionError> {
    Err(ZcodeConnectionError::RemoteRpcError(format!("Session is not active: {session}")))
}

struct Fake {
    replies: VecDeque<Result<Value, ZcodeConnectionError>>,
    calls: Vec<(String, String, Value)>,
}

impl Fake {
    fn new(replies: Vec<Result<Value, ZcodeConnectionError>>) -> Self {
        Self { replies: replies.into(), calls: Vec::new() }
    }
}

impl SyncTransport for Fake {
    async fn call(
        &mut self,
        service: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, ZcodeConnectionError> {
        self.calls.push((service.into(), method.into(), params));
        self.replies.pop_front().unwrap_or(Err(ZcodeConnectionError::ProtocolError))
    }
}

fn methods(fake: &Fake) -> Vec<&str> {
    fake.calls.iter().map(|(_, method, _)| method.as_str()).collect()
}

#[test]
fn step_table() {
    let ok = ack("s1");
    let other = json!({"accepted": true, "sessionId": "s2"});
    let refused = json!({"accepted": false, "sessionId": "s1"});
    let inactive_text = "Session is not active: s1";
    let cases: Vec<(Reply<'_>, bool, Step)> = vec![
        (Reply::Ack(&ok), true, Step::Admitted(Admitted { turn_id: Some("t1".into()), state_revision: Some(3) })),
        (Reply::Ack(&refused), true, Step::Fail(NOT_ACKNOWLEDGED.into())),
        (Reply::Ack(&other), true, Step::Fail(OTHER_SESSION.into())),
        (Reply::Remote(inactive_text), true, Step::Resume),
        (Reply::Remote(inactive_text), false, Step::Fail(inactive_text.into())),
        (Reply::Remote("boom"), true, Step::Fail("boom".into())),
        (Reply::Unknown, true, Step::Fail(OUTCOME_UNKNOWN.into())),
    ];
    for (reply, may_resume, expected) in cases {
        assert_eq!(step(reply, "s1", may_resume), expected, "{reply:?} resume={may_resume}");
    }
}

#[test]
fn reply_maps_only_remote_text_and_unknown_transport() {
    let good = Ok(ack("s1"));
    assert_eq!(reply(&good), Reply::Ack(&ack("s1")));
    let remote = Err(ZcodeConnectionError::RemoteRpcError("x".into()));
    assert_eq!(reply(&remote), Reply::Remote("x"));
    for error in [ZcodeConnectionError::TimedOut, ZcodeConnectionError::OutcomeUnknown] {
        assert_eq!(reply(&Err(error)), Reply::Unknown);
    }
}

#[test]
fn pending_permission_table() {
    let cases = [
        (json!({"runtime": {"pendingRequestIds": ["r1"]}}), Some(PENDING_PERMISSION)),
        (json!({"runtime": {"pendingRequestIds": []}}), None),
        (json!({"runtime": {}}), None),
        (json!({"runtime": {"pendingRequestIds": "r1"}}), None),
        (json!(null), None),
    ];
    for (snapshot, expected) in cases {
        assert_eq!(pending_permission(&snapshot), expected, "{snapshot}");
    }
}

#[test]
fn resume_matches_prefers_nested_session() {
    let cases = [
        (json!({"session": {"sessionId": "s1"}}), "s1", true),
        (json!({"sessionId": "s1"}), "s1", true),
        (json!({"session": {"sessionId": "s2"}, "sessionId": "s1"}), "s1", false),
        (json!({"session": {}, "sessionId": "s1"}), "s1", true),
        (json!({"sessionId": "s2"}), "s1", false),
        (json!({}), "s1", false),
    ];
    for (payload, session, expected) in cases {
        assert_eq!(resume_matches(&payload, session), expected, "{payload}");
    }
}

#[test]
fn gate_table_follows_route_order() {
    let cases = [
        (Gate { held: false, permission: None }, None),
        (Gate { held: true, permission: None }, Some(HELD_REFUSAL.to_owned())),
        (Gate { held: false, permission: Some("wait") }, Some("wait".to_owned())),
        (Gate { held: true, permission: Some("wait") }, Some("wait".to_owned())),
    ];
    for (gate, expected) in cases {
        assert_eq!(admit_gate(&gate), expected);
    }
}

#[tokio::test]
async fn refused_gate_makes_no_native_call() {
    let mut fake = Fake::new(vec![]);
    let outcome = send(&mut fake, &Gate { held: true, permission: None }, &|_: &str| false, &workspace(), "s1", "i1", "hi").await;
    assert_eq!(outcome, Outcome::Refused(HELD_REFUSAL.into()));
    assert!(fake.calls.is_empty());
}

#[tokio::test]
async fn happy_path_sends_one_prompt_and_admits() {
    let mut fake = Fake::new(vec![Ok(ack("s1"))]);
    let outcome = send(&mut fake, &Gate { held: false, permission: None }, &|_: &str| false, &workspace(), "s1", "i1", "hi").await;
    assert_eq!(
        outcome,
        Outcome::Admitted(Admitted { turn_id: Some("t1".into()), state_revision: Some(3) })
    );
    assert_eq!(methods(&fake), vec!["sendPrompt"]);
    assert_eq!(fake.calls[0].0, "zcode-agent");
    assert_eq!(
        fake.calls[0].2,
        json!([{"workspacePath": WORKSPACE_ID, "workspaceIdentity": WORKSPACE_ID, "workspaceKey": WORKSPACE_ID,
            "sessionId": "s1", "inputId": "i1", "content": "hi"}])
    );
}

#[tokio::test]
async fn inactive_session_resumes_once_then_sends_again() {
    let resumed = json!({"session": {"sessionId": "s1"}});
    let mut fake = Fake::new(vec![inactive("s1"), Ok(resumed), Ok(ack("s1"))]);
    let outcome = send(&mut fake, &Gate { held: false, permission: None }, &|_: &str| false, &workspace(), "s1", "i1", "hi").await;
    assert!(matches!(outcome, Outcome::Admitted(_)));
    assert_eq!(methods(&fake), vec!["sendPrompt", "resumeSession", "sendPrompt"]);
    assert_eq!(fake.calls[1].2[0]["sessionId"], "s1");
}

#[tokio::test]
async fn rejected_resume_fails_without_a_second_prompt() {
    let mut fake = Fake::new(vec![inactive("s1"), Ok(json!({"sessionId": "other"}))]);
    let outcome = send(&mut fake, &Gate { held: false, permission: None }, &|_: &str| false, &workspace(), "s1", "i1", "hi").await;
    assert_eq!(outcome, Outcome::Failed(RESUME_REJECTED.into()));
    assert_eq!(methods(&fake), vec!["sendPrompt", "resumeSession"]);
}

#[tokio::test]
async fn second_inactive_error_is_terminal() {
    let mut fake = Fake::new(vec![inactive("s1"), Ok(json!({"sessionId": "s1"})), inactive("s1")]);
    let outcome = send(&mut fake, &Gate { held: false, permission: None }, &|_: &str| false, &workspace(), "s1", "i1", "hi").await;
    assert_eq!(outcome, Outcome::Failed("Session is not active: s1".into()));
    assert_eq!(methods(&fake), vec!["sendPrompt", "resumeSession", "sendPrompt"]);
}

#[tokio::test]
async fn unknown_outcome_is_never_replayed() {
    let mut fake = Fake::new(vec![Err(ZcodeConnectionError::TimedOut), Ok(ack("s1"))]);
    let outcome = send(&mut fake, &Gate { held: false, permission: None }, &|_: &str| false, &workspace(), "s1", "i1", "hi").await;
    assert_eq!(outcome, Outcome::Failed(OUTCOME_UNKNOWN.into()));
    assert_eq!(methods(&fake), vec!["sendPrompt"]);
}

#[tokio::test]
async fn hold_set_during_resume_refuses_the_second_prompt() {
    let resumed = json!({"session": {"sessionId": "s1"}});
    let mut fake = Fake::new(vec![inactive("s1"), Ok(resumed), Ok(ack("s1"))]);
    let outcome = send(&mut fake, &Gate { held: false, permission: None }, &|_: &str| true, &workspace(), "s1", "i1", "hi").await;
    assert_eq!(outcome, Outcome::Refused(HELD_REFUSAL.into()));
    assert_eq!(methods(&fake), vec!["sendPrompt", "resumeSession"]);
}

#[tokio::test]
async fn pending_permission_in_resume_snapshot_refuses_the_second_prompt() {
    let resumed = json!({"session": {"sessionId": "s1"}, "runtime": {"pendingRequestIds": ["r1"]}});
    let mut fake = Fake::new(vec![inactive("s1"), Ok(resumed), Ok(ack("s1"))]);
    let outcome = send(&mut fake, &Gate { held: false, permission: None }, &|_: &str| false, &workspace(), "s1", "i1", "hi").await;
    assert_eq!(outcome, Outcome::Refused(PENDING_PERMISSION.into()));
    assert_eq!(methods(&fake), vec!["sendPrompt", "resumeSession"]);
}
