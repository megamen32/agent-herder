use super::*;
use job::preview;

#[test]
fn reconnect_never_launches_the_same_input_twice() {
    let dir = tempfile::tempdir().unwrap();
    let connect = || Store(dir.path().to_owned());
    assert!(connect().claim("input/1").unwrap());
    assert!(!connect().claim("input/1").unwrap());
    assert!(connect().claim("input/2").unwrap());
}

#[test]
fn existing_claim_is_visible_before_any_new_claim() {
    let dir = tempfile::tempdir().unwrap();
    let connect = || Store(dir.path().to_owned());
    assert!(!connect().is_claimed("input/1").unwrap());
    assert!(connect().claim("input/1").unwrap());
    assert!(connect().is_claimed("input/1").unwrap());
    assert!(!connect().is_claimed("input/2").unwrap());
}

#[test]
fn gateway_routes_and_unknown_ack() {
    let o = json!({"message":"run","inputId":"i","expectedTaskBinding":{"name":"x","cwd":"/","generation":"1"}});
    assert!(matches!(
        request("sendMessage", "agent:a", &o, None),
        Ok(Request::Send("i", "run"))
    ));
    assert!(send_options(&o, true).is_err());
    assert!(request("getSession", "hermes-job-a", &o, None).is_err());
    assert!(request("createSession", "", &json!({"healthRecovery":true}), None).is_err());
    assert!(matches!(
        request("getMessageAdmission", "agent:a", &o, Some("i")),
        Ok(Request::Receipt("i"))
    ));
    for bad in [
        json!({"message":"x"}),
        json!({"inputId":"i","message":" "}),
        json!({"message":"x","inputId":"i","steer":true}),
    ] {
        assert!(send_options(&bad, false).is_err());
    }
    assert_eq!(receipt("agent:a", "i", Value::Null), unknown("i"));
    assert_eq!(unknown("i")["nonRetryable"], true);
    let rejected = json!({"ok":false,"notSubmitted":true});
    assert_eq!(receipt("agent:a", "i", rejected.clone()), rejected);
}

#[test]
fn preserves_native_binding_and_checks_identity() {
    let data = json!({"ok":true,"session":{"id":"agent:a","harness":"hermes","title":"x","cwd":"/","model":null,"status":"idle","lastActivity":"","needsPermission":false,"meta":{"nativeSessionId":"native","taskBinding":{"generation":"1"}}}});
    let row = session(data.clone(), "agent:a", "local").unwrap();
    assert_eq!(row["meta"], data["session"]["meta"]);
    assert!(row.get("model").is_none());
    assert!(session(data, "agent:b", "local").is_err());
}

#[test]
fn gateway_is_local_only() {
    for bad in [
        "https://localhost",
        "http://remote",
        "http://user@localhost",
        "http://127.0.0.1.evil",
    ] {
        assert!(endpoint(bad).is_err());
    }
    assert_eq!(
        endpoint("http://127.0.0.1:123/a?b").unwrap().as_str(),
        "http://127.0.0.1:123/v1/agent-resume/task"
    );
}

#[test]
fn receipts_are_scoped_and_never_resubmit() {
    let ack = json!({"ok":true,"admitted":true,"inputId":"i","sessionKey":"agent:a","pending":true});
    for (id, input, data, state) in [
        ("agent:a", "i", ack.clone(), "admitted"),
        ("agent:b", "i", ack.clone(), "unknown"),
        ("agent:a", "x", ack, "unknown"),
        ("agent:a", "i", Value::Null, "unknown"),
        ("agent:a", "i", json!({"ok":true,"state":"not_found"}), "not_found"),
    ] {
        assert_eq!(admission(id, input, &data), state);
    }
}

#[test]
fn noise_does_not_extend_watchdog() {
    for line in [
        "",
        "Initializing agent...",
        "────────",
        "session_id: abc",
        "Session ID: xyz",
    ] {
        assert_eq!(preview(line), None);
    }
    assert_eq!(preview(" tool running ").as_deref(), Some("tool running"));
    assert!(!preview("Authorization: Bearer secret").unwrap().contains("secret"));
}

