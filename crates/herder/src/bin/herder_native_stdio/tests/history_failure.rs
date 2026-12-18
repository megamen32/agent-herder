use super::*;

#[test]
fn chatgpt_status_uses_only_the_authorized_cached_route() {
    let mut f = Fixture::new();
    f.policy.harness = "chatgpt".into();
    f.own();
    for request in [
        catalog::Session::Status {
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
    });
    let result = handle(
        &identity("alice"),
        None,
        &request,
        &f.policy,
        &f.policy.instance,
        &f.root,
        &|method, _| {
            assert_eq!(method, "getSessionMessages");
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
