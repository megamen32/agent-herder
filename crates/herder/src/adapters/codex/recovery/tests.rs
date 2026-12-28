use super::*;

#[test]
fn recovery_separates_a_lost_turn_from_a_native_stop() {
    let interrupted = json!({
        "status": "interrupted", "startedAt": 100, "completedAt": null, "durationMs": null,
    });
    assert_eq!(
        recovery_failure(&interrupted),
        Some(RecoveryFailure::Interrupted)
    );

    let mut timed_interruption = interrupted.clone();
    timed_interruption["completedAt"] = json!(105);
    timed_interruption["durationMs"] = json!(5000);
    assert_eq!(
        recovery_failure(&timed_interruption),
        Some(RecoveryFailure::Interrupted)
    );

    timed_interruption["abortReason"] = json!("interrupted");
    assert_eq!(
        recovery_failure(&timed_interruption),
        Some(RecoveryFailure::Interrupted)
    );

    let mut explicitly_stopped = timed_interruption;
    explicitly_stopped["stopReason"] = json!("user");
    assert_eq!(recovery_failure(&explicitly_stopped), None);

    let mut superseded = interrupted.clone();
    superseded["abortReason"] = json!("replaced");
    assert_eq!(recovery_failure(&superseded), None);

    let mut older_history = interrupted;
    older_history.as_object_mut().unwrap().remove("completedAt");
    assert_eq!(
        recovery_failure(&older_history),
        Some(RecoveryFailure::Interrupted)
    );
}

#[test]
fn disconnected_interrupted_thread_is_recoverable_without_an_active_turn() {
    let thread = json!({
        "status": {"type": "active", "activeFlags": []},
        "activeTurnId": null,
        "turns": [{"status": "interrupted", "startedAt": 100, "completedAt": null}],
    });
    assert!(is_interrupted_after_disconnect(&thread));
}

#[test]
fn a_refused_account_or_model_is_not_a_passing_failure() {
    use RecoveryFailure::{Refused, Retryable, Throttled};
    for (info, expected) in [
        (json!("unauthorized"), Refused),
        (json!({"httpConnectionFailed":{"httpStatusCode":401}}), Refused),
        (json!({"responseStreamConnectionFailed":{"httpStatusCode":404}}), Refused),
        (json!({"responseTooManyFailedAttempts":{"httpStatusCode":429}}), Throttled),
        (json!({"httpConnectionFailed":{"httpStatusCode":502}}), Retryable),
        (json!({"httpConnectionFailed":{}}), Retryable),
    ] {
        assert_eq!(classify_terminal_error(&info), expected, "{info}");
    }
}

#[test]
fn terminal_errors_outside_the_typed_allowlist_are_recoverable() {
    for (status, error) in [
        (
            "failed",
            json!({"codexErrorInfo":{"httpConnectionFailed":{"httpStatusCode":400}}}),
        ),
        ("failed", json!({"codexErrorInfo":"newErrorKind"})),
        ("failed", json!({"message":"HTTP 400"})),
        ("interrupted", json!({"message":"HTTP 400"})),
    ] {
        let turn = json!({"status":status,"startedAt":100,"completedAt":101,"error":error});
        assert_eq!(
            recovery_failure(&turn),
            Some(RecoveryFailure::Retryable),
            "{turn}"
        );
        let mut legacy = turn.clone();
        legacy.as_object_mut().unwrap().remove("completedAt");
        assert_eq!(
            recovery_failure(&legacy),
            Some(RecoveryFailure::Retryable),
            "{legacy}"
        );

        for (field, value) in [
            ("stopReason", "user"),
            ("abortReason", "replaced"),
            ("status", "completed"),
        ] {
            let mut settled = turn.clone();
            settled[field] = json!(value);
            assert_eq!(recovery_failure(&settled), None, "{settled}");
        }
    }

    let unknown_reason = json!({
        "status": "failed",
        "startedAt": 100,
        "completedAt": 101,
        "reason": "newNativeFailureReason",
        "error": {"codexErrorInfo": "newErrorKind"},
    });
    assert_eq!(
        recovery_failure(&unknown_reason),
        Some(RecoveryFailure::Retryable)
    );
}

#[test]
fn retry_429_requires_the_same_terminal_failure_and_cooldown_from_completion() {
    let boundary = RecoveryBoundary {
        turn_id: "failed".into(),
        input_item_id: "input".into(),
        cwd: "/project".into(),
        provider: "opencodex".into(),
        model: Some("saved".into()),
        started_at_ms: 1000,
        last_work_at_ms: Some(1000),
        failure: RecoveryFailure::Throttled,
        ancestors: vec![],
    };
    let mut turn = json!({"id": "failed", "status": "failed", "startedAt": 1, "completedAt": 100,
        "error": {"message": "exceeded retry limit, last status: 429 Too Many Requests",
                  "codexErrorInfo": {"responseTooManyFailedAttempts": {"httpStatusCode": 429}}}});
    let ready = |turn: &Value, now| {
        matches!(
            retry_after_throttle(turn, &boundary, now),
            SameRouteRetry::Ready
        )
    };
    assert!(!ready(&turn, 99));
    assert!(!ready(&turn, 129));
    assert!(ready(&turn, 130));
    turn["stopReason"] = json!("user");
    assert!(!ready(&turn, 130));
    turn["stopReason"] = Value::Null;
    turn["id"] = json!("later-turn");
    assert!(!ready(&turn, 130));
    turn["id"] = json!("failed");
    for info in [
        json!("usageLimitExceeded"),
        json!("rateLimitExceeded"),
        json!("other"),
        Value::Null,
    ] {
        turn["error"]["codexErrorInfo"] = info;
        assert!(matches!(
            retry_after_throttle(&turn, &boundary, 130),
            SameRouteRetry::Hold
        ));
    }
    for code in ["serverOverloaded", "server_overloaded"] {
        turn["error"] = json!({"codex_error_info":code});
        assert!(!ready(&turn, 129));
        assert!(ready(&turn, 130));
    }
}

pub(super) const BASE_URL: &str = "http://127.0.0.1:19090/v1";
pub(super) const BEARER: &str = "synthetic-bearer-for-fixture";

#[test]
fn recovery_distinguishes_async_progress_from_an_unanswered_question() {
    let mut items = vec![json!({"type":"userMessage","id":"original"})];
    // The reported thread had 504 items in its fully hydrated latest turn.
    for i in 0..500 {
        items.push(json!({"type":"reasoning","id":format!("reasoning-{i}")}));
    }
    let question = json!({"type":"agentMessage","id":"ask","phase":"final_answer",
        "delivery":"async","questions":[{"title":"Sign in?"}]});
    items.push(question);
    let check = |items: &[Value]| {
        items
            .iter()
            .rev()
            .find_map(|item| match tail_item(item, Some("original"), false) {
                RecoveryTail::Earlier => None,
                RecoveryTail::Continue(id) => Some(Some(id.to_owned())),
                RecoveryTail::Hold => Some(None),
            })
            .flatten()
    };
    assert_eq!(check(&items), None);
    items.push(json!({"type":"reasoning","id":"tail"}));
    assert_eq!(check(&items), None);
    items.push(
        json!({"type":"agentMessage","id":"progress","phase":"commentary",
        "text":"Continuing the independent work","questions":null}),
    );
    assert_eq!(check(&items).as_deref(), Some("original"));

    items.push(
        json!({"type":"agentMessage","id":"done","phase":"final_answer",
        "text":"Finished","delivery":null}),
    );
    assert_eq!(check(&items), None);
}
pub(super) const RPC_FIXTURE: &str = r#"
import json, os, sys
from pathlib import Path

home = Path(os.environ["CODEX_HOME"])
case = (home / "case").read_text()
started = False
loaded = case in ("already-loaded", "own-warm", "own-bad-key", "own-held")
model = "old-model"
resumed = False
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method, params = request["method"], request["params"]
    with (home / "calls").open("a") as calls:
        print(method, file=calls)
    thread = {"id": "saved-thread", "source": "appServer", "cwd": str(home),
              "modelProvider": "pinned", "model": model,
              "status": {"type": "idle" if loaded else "notLoaded"}}
    if case == "root-held":
        thread.update(status={"type":"systemError"}, canAcceptDirectInput=True)
    if case.startswith(("goal-", "resumed-")):
        thread.update(path=str(home / "sessions" / "rollout-saved-thread.jsonl"),
                      status={"type":"idle"}, canAcceptDirectInput=True)
    if method == "initialize":
        result = {"codexHome": str(home)}
    elif method == "thread/read":
        result = {"thread": thread}
    elif method == "thread/list":
        result = {"data": [{k:v for k,v in thread.items() if k != "canAcceptDirectInput"}], "nextCursor": None}
    elif method == "thread/loaded/list":
        result = {"data": ["saved-thread"] if loaded else [], "nextCursor": None}
    elif method == "thread/turns/list":
        assert params["itemsView"] == "summary" and params["limit"] == 1
        result = {"data": [{"id": "old-turn", "status": "failed", "startedAt": 100,
                            "completedAt": 101, "itemsView": "summary",
                            "error": {"codexErrorInfo": "serverOverloaded" if case == "root-held" else "usageLimitExceeded"},
                            "items": [{"type": "userMessage", "id": "user-item"}]}]}
        if case == "cold-same":
            turn = result["data"][0]
            turn["error"] = {"message":"provider rejected this request with HTTP 400"}
            if started:
                turn.update(id="new-turn", items=[{"type":"userMessage","id":"recovery-input"}])
        if case.startswith("goal-"):
            turn = result["data"][0]
            turn.update(rootTurnId="old-turn", error={
                "codexErrorInfo": {"responseTooManyFailedAttempts": {"httpStatusCode": 429}}})
            if not case.startswith("goal-composer-"):
                turn["items"] = []
        if case.startswith("resumed-"):
            turn = result["data"][0]
            turn.update(rootTurnId="old-turn", items=[
                {"type":"agentMessage", "id":"progress", "phase":"commentary", "text":"Working"}
            ], error={"codexErrorInfo":{"responseTooManyFailedAttempts":{"httpStatusCode":429}}})
        if case in ("goal-composer-finished", "goal-composer-superseded", "goal-composer-running"):
            result["data"][0]["status"] = {"goal-composer-finished": "completed",
                "goal-composer-superseded": "completed", "goal-composer-running": "inProgress"}[case]
            if case == "goal-composer-superseded":
                result["data"][0].update(id="new-turn", items=[{"type":"userMessage","id":"new-input"}])
        if case.startswith("throttle-"):
            result["data"][0]["error"] = {
                "codexErrorInfo": {"responseTooManyFailedAttempts": {"httpStatusCode": 429}}}
    elif method == "thread/goal/get":
        if case == "goal-composer-unavailable":
            print(json.dumps({"id": request["id"], "error": {"code": -32601, "message": "goal unavailable"}}), flush=True)
            continue
        result = {"goal": None}
        if case.startswith("goal-") and case != "goal-cleared":
            status = {"goal-active": "active", "goal-paused": "paused", "goal-complete": "complete"}.get(case, "blocked")
            result["goal"] = {"threadId":"saved-thread", "status": status,
                              "createdAt": 99 if case == "goal-composer-preexisting" else 100,
                              "updatedAt": 105 if case.endswith("blocked-later") else 101}
    elif method == "thread/items/list":
        assert params["turnId"] == "old-turn" or case == "cold-same" and started and params["turnId"] == "new-turn"
        if params["sortDirection"] == "asc":
            key = "codex-recovery:" + "a"*64 + (":fallback" if case == "own-bad-key" else ":primary")
            result = {"data":[{"turnId":"old-turn","item":{"id":"user-item","type":"userMessage","clientId":key}}],"nextCursor":None}
        else:
            turn_id = params["turnId"]
            input_id = "recovery-input" if turn_id == "new-turn" else "user-item"
            result = {"data":[{"turnId":turn_id,"item":{"id":input_id,"type":"userMessage"}}],"nextCursor":None}
        if case.startswith("goal-") and not case.startswith("goal-composer-"):
            result = {"data": [{"turnId":"old-turn","item":{"id":"work","type":"commandExecution"}}],
                      "nextCursor":None}
            if case == "goal-question":
                result["data"].insert(0, {"turnId":"old-turn", "item":{"id":"question","type":"agentMessage",
                    "phase":"final_answer","delivery":"async","questions":[{"title":"Approve?"}]}})
        if case.startswith("resumed-"):
            items = [
                {"type":"commandExecution","id":"tool","status":"completed"},
                {"type":"agentMessage","id":"progress","phase":"commentary","text":"Working"}
            ]
            if case == "resumed-question":
                items.insert(0, {"type":"agentMessage","id":"question","phase":"final_answer",
                    "delivery":"async","questions":[{"title":"Approve?"}]})
            if case == "resumed-final":
                items.insert(0, {"type":"agentMessage","id":"final","phase":"final_answer","text":"Done"})
            result = {"data":[{"turnId":"old-turn","item":item} for item in items],"nextCursor":None}
    elif method == "thread/queue/list":
        result = {"data": [{"id":"queued-input"}] if case == "goal-composer-queued" else []}
    elif method == "config/read":
        bearer = "another-synthetic-fixture-bearer" if resumed and case == "rotated" else "synthetic-bearer-for-fixture"
        result = {"config": {"model_providers": {"pinned": {"wire_api": "responses"},
            "alternate": {"wire_api": "responses", "base_url": "http://127.0.0.1:19090/v1",
                          "experimental_bearer_token": bearer}}}}
        providers = result["config"]["model_providers"]
        if case == "throttle-subscription":
            providers["pinned"]["requires_openai_auth"] = True
        oauth_endpoints = {
            "throttle-oauth-proxy": "http://192.0.2.10:10100/v1",
            "throttle-oauth-openai": "https://api.openai.com/v1",
            "throttle-oauth-chatgpt": "https://chatgpt.com./backend-api/codex",
        }
        if case in oauth_endpoints:
            providers["pinned"].update(requires_openai_auth=True, base_url=oauth_endpoints[case])
        if case == "throttle-unconfigured":
            del providers["pinned"]
    elif method == "configRequirements/read":
        result = {"requirements": {"modelProviders": {"pinned": {}}} if case == "managed" else None}
    elif method == "thread/unsubscribe":
        assert case == "own-warm" and params["threadId"] == "saved-thread"
        loaded = False
        result = {"status":"unsubscribed"}
    elif method == "thread/resume":
        assert params["threadId"] == "saved-thread"
        if case == "cold-same":
            assert params["model"] == "old-model" and "config" not in params
            resumed = loaded = True
            result = {"thread": dict(thread, model=model, status={"type": "idle"}),
                      "model": model, "modelProvider": "pinned", "cwd": str(home)}
            print(json.dumps({"id": request["id"], "result": result}), flush=True)
            continue
        assert params["modelProvider"] == "pinned"
        assert params["config"]["model_providers.pinned.base_url"] == "http://127.0.0.1:19090/v1"
        assert params["config"]["model_providers.pinned.experimental_bearer_token"] == "synthetic-bearer-for-fixture"
        if case in ("rejected", "uncertain"):
            code = -32600 if case == "rejected" else -32000
            print(json.dumps({"id": request["id"], "error": {"code": code,
                "message": "native error echo: synthetic-bearer-for-fixture"}}), flush=True)
            continue
        resumed = loaded = True
        model = model if case == "ignored" else params["model"]
        result = {"thread": dict(thread, model=model, status={"type": "idle"}),
                  "model": model, "modelProvider": "pinned", "cwd": str(home)}
    elif method == "turn/start":
        assert params["threadId"] == "saved-thread"
        assert params["clientUserMessageId"] == "exact-request"
        started = True
        result = {"turn": {"id": "new-turn", "status": "inProgress"}}
    else:
        raise RuntimeError("unexpected fixture method")
    print(json.dumps({"id": request["id"], "result": result}), flush=True)
"#;

