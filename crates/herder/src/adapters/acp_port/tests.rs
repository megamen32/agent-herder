use super::*;

#[test]
fn profile_and_list() {
    assert!(!methods(&json!({}), false).contains(&"resumeSession"));
    assert!(!methods(&json!({}), false).contains(&"respondPermission"));
    assert!(methods(&json!({"sessionCapabilities":{"list":{}}}), true).contains(&"listSessions"));
    assert_eq!(native("acp:a:", "acp:b:s"), None);
    assert_eq!(native("acp:a:", "acp:a:s"), Some("s"));
    let rows =
        sessions(&json!({"sessions":[{"sessionId":"s","cwd":"/x"}]}), "acp:a:", "claude", "h", &Value::Null, "now")
            .unwrap();
    assert_eq!(rows[0]["id"], "acp:a:s");
    assert!(methods(&json!({"sessionCapabilities":{"list":{}}}), false).contains(&"getSession"));
    assert!(!methods(&json!({}), false).contains(&"getSession"));
    assert_eq!(lookup(&rows, "acp:a:s", false), Some(rows[0].clone()));
    assert_eq!(lookup(&rows, "acp:a:other", false), Some(Value::Null));
    assert_eq!(lookup(&rows, "acp:a:s", true), None);
    assert_eq!(lookup(&json!([rows[0],rows[0]]), "acp:a:s", false), None);
}

#[test]
fn interrupts_are_scoped_and_single_use() {
    let p = Params {
        permission_id: Some("p".into()),
        response: Some(PermissionResponse::Allow),
        input_id: Some("i".into()),
        ..Default::default()
    };
    let opts = json!({"inputId":"i"});
    assert_eq!(interrupt("cancelTurn", &p, Some(&opts), None), Interrupt::Cancel);
    assert_eq!(interrupt("stopSession", &p, Some(&json!({})), None), Interrupt::Reject);
    for (active, permission, want) in [
        (Some(&opts), Some("p"), Interrupt::Resolve),
        (None, Some("p"), Interrupt::Reject),
        (Some(&opts), None, Interrupt::Reject),
        (Some(&opts), Some("q"), Interrupt::Reject),
    ] {
        assert_eq!(interrupt("respondPermission", &p, active, permission), want);
    }
    for f in [
        json!({"id":9,"method":"session/request_permission","params":{"sessionId":"s"}}),
        json!({"method":"session/update","params":{"sessionId":"s","update":{}}}),
    ] {
        assert!(accepts(&f, "s", "sendMessage", false));
        assert!(!accepts(&f, "other", "sendMessage", false));
        assert!(!accepts(&f, "s", "sendMessage", true));
    }
}

#[test]
fn mutations() {
    let p = Params { model: Some("Lite".into()), ..Default::default() };
    assert_eq!(request("changeModel", "s", &p, "/", true).unwrap().0, "session/set_config_option");
    for (f, expected) in
        [(json!({"error":{"code":-32601}}), true), (json!({"error":{"code":-32000}}), false), (Value::Null, false)]
    {
        assert_eq!(fallback("changeModel", &f, false), expected);
        assert!(!fallback("sendMessage", &f, false));
        assert!(!fallback("changeModel", &f, true));
    }
    assert_eq!(control("sendMessage", &json!({"stopReason":"cancelled"}))["ok"], false);
    assert_eq!(control("sendMessage", &json!({"stopReason":"end_turn"}))["ok"], true);
}

#[test]
fn never_grant_persistent_permission() {
    let f = json!({"id":"a","params":{"options":[{"kind":"allow_always","optionId":"all"},{"kind":"allow_once","optionId":"one"}]}});
    assert_eq!(answer(&f, Some(PermissionResponse::Allow))["result"]["outcome"]["optionId"], "one");
    assert_eq!(answer(&f, Some(PermissionResponse::Deny))["result"]["outcome"]["outcome"], "cancelled");
}

#[test]
fn scoped_history() {
    let mut rows = vec![];
    for (id, kind) in [("other", "user_message_chunk"), ("s", "agent_message_chunk"), ("s", "tool_call_update")] {
        update(
            &mut rows,
            "s",
            &json!({"sessionId":id,"update":{"sessionUpdate":kind,"content":{"text":"hi"},"rawOutput":"passed"}}),
        );
    }
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["parts"][1]["output"], "passed");
}
