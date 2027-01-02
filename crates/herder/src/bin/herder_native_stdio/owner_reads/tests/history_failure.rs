use super::*;

#[test]
fn mcp_limit_read_uses_the_authorized_native_session() {
    let mut f = Fixture::new();
    f.policy.harness = "claude".into();
    f.create("alice", "owned", &f.policy.instance, "chan_01Room");
    assert_eq!(native_reference("claude-web:chan_01Room", &f.policy, &f.policy.instance).as_deref(), Some("chan_01Room"));
    let call = catalog::dispatch("session_status", json!({"session_ref":"claude-web:chan_01Room","include_limit":true})).unwrap();
    assert_eq!(call.access, catalog::Access::Read);
    let data = payload(f.invoke(call.request.into_owner_read(), |method, params| {
        assert_eq!(method, "getSession");
        assert_eq!(params, json!({"id":"chan_01Room","options":{"includeLimit":true}}));
        Ok(json!({"id":"chan_01Room","meta":{"limit":{"status":"limited"}}}))
    }));
    assert_eq!(data["limit"]["status"], "limited");
}

#[test]
fn chatgpt_status_uses_only_the_authorized_cached_route() {
    let mut f = Fixture::new();
    f.policy.harness = "chatgpt".into();
    f.own();
    for request in [
        catalog::Session::Status {
            include_limit: None,
            session_ref: "owned".into(),
        },
        catalog::Session::WatchSnapshot {
            session_ref: "owned".into(),
        },
    ] {
        let request = catalog::Request::Session(request).into_owner_read();
        let data = payload(f.invoke(request, |method, params| {
            assert_eq!(method, "watchdogObserve");
            assert_eq!(params["statusOnly"], true);
            assert_eq!(params["id"], "native-owned");
            Ok(json!({"id":"native-owned","status":"idle","assistant":"done","input":"private"}))
        }));
        assert_eq!(data["status"], "idle");
        assert_eq!(data["assistant"], "done");
        assert_eq!(data["complete"], false);
        assert!(!data.to_string().contains("private"));
    }
}

#[test]
fn history_failure_keeps_authorized_owner_and_native_delay() {
    let f = Fixture::new();
    f.own();
    let request = catalog::Request::Session(catalog::Session::Messages {
        session_ref: "owned".into(),
        cursor: None,
        last: None,
    });
    let result = handle(
        &identity("alice"),
        None,
        &request,
        &f.policy,
        &f.policy.instance,
        &f.root,
        &|method, params| {
            assert_eq!(method, "getSessionMessagesPage");
            assert_eq!(params, json!({"id":"native-owned","limit":200}));
            Err(ReadFailure::RateLimited(Some(4200)))
        },
    )
    .unwrap();
    assert_eq!(result.is_error, Some(true));
    let data = payload(result);
    assert_eq!(data["owner"], f.policy.instance.instance_id);
    assert_eq!(data["stage"], "provider");
    assert_eq!(data["error"], "rate_limited");
    assert_eq!(data["retry_after_ms"], 4200);
    assert!(data.get("page").is_none());
}
