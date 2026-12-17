use herder::mcp::catalog::{discovery, dispatch, legacy_deprecation};
use serde_json::json;

#[test]
fn one_shot_waits_have_a_single_public_entry() {
    let args = json!({"session_ref":"session:a","request_key":"resume-after:wait_abc","wake_message":"continue",
        "kind":{"kind":"scheduled","trigger":{"kind":"at","at":"2030-01-01T00:00:00Z"},"binding":{"human_request_id":"q","expires_at":"2030-01-01T00:00:00Z"}}});
    let direct = dispatch("wait_register", args.clone()).unwrap();
    for (alias, target, input) in [
        ("resume_after", "wait_register", args.clone()),
        (
            "resume_after_status",
            "automation_get",
            json!({"rule_ref":"wait-rule:x"}),
        ),
        (
            "resume_after_cancel",
            "automation_delete",
            json!({"rule_ref":"wait-rule:x","revision":1}),
        ),
    ] {
        assert_eq!(legacy_deprecation(alias, &input).unwrap()["use"], target);
        assert_eq!(
            dispatch(alias, input.clone()).unwrap().request,
            dispatch(target, input).unwrap().request
        );
    }
    assert_eq!(
        dispatch("resume_after", args).unwrap().request,
        direct.request
    );
    assert!(
        !discovery()
            .iter()
            .any(|t| t.name.starts_with("resume_after"))
    );
}
