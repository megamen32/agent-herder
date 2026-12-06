#[test]
fn opencode_wait_register_has_owner_runtime_and_caller_context() {
    let owner = include_str!("../src/bin/herder_native_stdio/owner_opencode.rs");
    let multi_owner = include_str!("../src/bin/herder_native_stdio/owner_multi.rs");
    let native_opencode = include_str!("../src/bin/herder_native_stdio/owner_native_opencode.rs");

    assert!(owner.contains("WorkflowApplication::workflow_jobs_path("));
    assert!(native_opencode.contains("wait_registration_automation"));
    assert_eq!(native_opencode.matches(".with_automatic_continuation(true)").count(), 2);
    assert!(owner.contains(".with_workflow_jobs(Some(workflow_jobs))"));
    assert!(owner.contains("with_caller_session(opened.owner.caller_session.clone())"));
    assert!(multi_owner.contains("fn register_route"));
    assert!(multi_owner.contains("self.by_session(&session)"));
}
