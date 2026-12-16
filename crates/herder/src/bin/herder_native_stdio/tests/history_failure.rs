use super::*;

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
