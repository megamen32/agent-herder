use super::{AwaitRoute, await_route, is_instance_scoped_listing, serves_listing};
use serde_json::json;

#[test]
fn instance_scoped_listings_name_their_serving_harnesses() {
    // The three listings are instance-scoped; nothing else is routed by it.
    for tool in ["workflow", "workflow_block", "job_list"] {
        assert!(
            is_instance_scoped_listing(tool),
            "{tool} is instance-scoped"
        );
    }
    for tool in ["sessions", "discover", "create", "deliver", "session"] {
        assert!(
            !is_instance_scoped_listing(tool),
            "{tool} keeps its own routing"
        );
    }
    // Await takes its instance and run identifiers from the nested target.
    assert_eq!(
        await_route(
            "wait",
            json!({"action":"await","target":{"kind":"session","session_ref":"s1"}}).as_object()
        ),
        Some(AwaitRoute::Session("s1".into()))
    );
    assert_eq!(
        await_route("wait", json!({"action":"await","target":{"kind":"workflow_run","run_id":"r","instance_ref":"codex-local"}}).as_object()),
        Some(AwaitRoute::Instance("codex-local".into()))
    );
    assert_eq!(
        await_route(
            "wait",
            json!({"action":"await","target":{"kind":"workflow_run","run_id":"r"}}).as_object()
        ),
        Some(AwaitRoute::Workflow("r".into()))
    );
    assert_eq!(
        await_route(
            "wait",
            json!({"action":"register","session_ref":"s"}).as_object()
        ),
        None
    );
    assert_eq!(
        await_route(
            "wait",
            json!({"action":"await","target":"{\"kind\":\"session\",\"session_ref\":\"s2\"}"})
                .as_object()
        ),
        Some(AwaitRoute::Session("s2".into()))
    );
    assert!(serves_listing("workflow", true, "codex"));
    assert!(serves_listing("workflow", true, "opencode"));
    assert!(serves_listing("job_list", true, "opencode"));
    assert!(serves_listing("workflow_block", true, "codex"));
    assert!(!serves_listing("workflow", false, "zcode"));
    assert!(!serves_listing("workflow_block", false, "zcode"));
    // Jobs also exist in the zcode owner's registry.
    assert!(serves_listing("job_list", true, "codex"));
    assert!(serves_listing("job_list", false, "zcode"));
    // A browser, unknown or unlabelled owner never answers these listings.
    for harness in [
        "chatgpt", "zai", "opencode", "hermes", "claude", "qoder", "",
    ] {
        assert!(
            !serves_listing("job_list", false, harness),
            "job_list/{harness}"
        );
        assert!(
            !serves_listing("workflow", false, harness),
            "workflow/{harness}"
        );
    }
}
