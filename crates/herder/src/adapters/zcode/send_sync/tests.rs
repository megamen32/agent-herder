use super::*;
use serde_json::json;
use std::collections::VecDeque;
use std::time::Duration;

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

/// A fake whose every call waits for its method's delay before it answers, so the budget is
/// exercised in real time with a few hundred milliseconds.
struct Slow {
    replies: VecDeque<Result<Value, ZcodeConnectionError>>,
    calls: Vec<String>,
    delay: fn(&str) -> Duration,
}

impl SyncTransport for Slow {
    async fn call(
        &mut self,
        _service: &str,
        method: &str,
        _params: Value,
    ) -> Result<Value, ZcodeConnectionError> {
        self.calls.push(method.into());
        tokio::time::sleep((self.delay)(method)).await;
        self.replies.pop_front().unwrap_or(Err(ZcodeConnectionError::ProtocolError))
    }
}

fn baseline() -> Result<Value, ZcodeConnectionError> {
    Ok(json!({"runtime": {"eventSeq": 5}}))
}

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

async fn await_with(fake: &mut Slow, budget: Duration) -> (Outcome, Duration) {
    let started = std::time::Instant::now();
    let outcome = send_and_await(
        fake,
        &Gate { held: false, permission: None },
        &|_: &str| false,
        &workspace(),
        "s1",
        "i1",
        "hi",
        budget,
    )
    .await;
    (outcome, started.elapsed())
}

#[tokio::test]
async fn the_budget_covers_baseline_send_and_wait() {
    // 150 ms baseline + 150 ms send leave 100 ms of a 400 ms budget. The one event read that
    // follows is cut at the deadline, and the admitted input is reported pending: 400 ms, not 15 s.
    let mut fake = Slow {
        replies: vec![baseline(), Ok(ack("s1"))].into(),
        calls: Vec::new(),
        delay: |method| if method == "readSessionEvents" { ms(200) } else { ms(150) },
    };
    let (outcome, elapsed) = await_with(&mut fake, ms(400)).await;
    assert_eq!(
        outcome,
        Outcome::Pending(Admitted { turn_id: Some("t1".into()), state_revision: Some(3) })
    );
    assert!(elapsed < ms(550), "{elapsed:?}");
    assert_eq!(fake.calls.first().map(String::as_str), Some("readSession"));
}

#[tokio::test]
async fn an_admitted_input_with_the_budget_spent_is_pending_and_not_failed() {
    // The prompt is acknowledged at 200 ms of 250 ms: the wait gets only the remainder.
    let mut fake = Slow {
        replies: vec![baseline(), Ok(ack("s1"))].into(),
        calls: Vec::new(),
        delay: |method| if method == "sendPrompt" { ms(200) } else { ms(0) },
    };
    let (outcome, elapsed) = await_with(&mut fake, ms(250)).await;
    assert!(matches!(outcome, Outcome::Pending(_)), "{outcome:?}");
    assert!(elapsed < ms(400), "{elapsed:?}");
    assert!(fake.calls.iter().filter(|m| *m == "readSessionEvents").count() <= 1, "{:?}", fake.calls);
}

#[tokio::test]
async fn a_send_that_outlives_the_deadline_is_unknown_not_refused() {
    // The prompt would be acknowledged after the deadline: its outcome is unknown, so the
    // journal keeps the input pending (Failed(OUTCOME_UNKNOWN) settles as pending), and nothing
    // is sent again.
    let mut fake = Slow {
        replies: vec![baseline(), Ok(ack("s1"))].into(),
        calls: Vec::new(),
        delay: |method| if method == "sendPrompt" { ms(1000) } else { ms(0) },
    };
    let (outcome, elapsed) = await_with(&mut fake, ms(200)).await;
    assert_eq!(outcome, Outcome::Failed(OUTCOME_UNKNOWN.into()));
    assert!(elapsed < ms(500), "{elapsed:?}");
    assert_eq!(fake.calls, vec!["readSession", "sendPrompt"]);
}

#[tokio::test]
async fn a_baseline_that_spends_the_budget_refuses_before_any_prompt() {
    // Nothing was sent, so the refusal is proven and the input is not left unknown.
    let mut fake = Slow {
        replies: vec![baseline(), Ok(ack("s1"))].into(),
        calls: Vec::new(),
        delay: |method| if method == "readSession" { ms(300) } else { ms(0) },
    };
    let (outcome, elapsed) = await_with(&mut fake, ms(200)).await;
    assert_eq!(outcome, Outcome::Refused(BUDGET_SPENT.into()));
    assert!(elapsed < ms(400), "{elapsed:?}");
    assert_eq!(fake.calls, vec!["readSession"]);
}
