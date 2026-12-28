#[test]
fn opencode_wait_register_has_owner_runtime_and_caller_context() {
    let owner = include_str!("../src/bin/herder_native_stdio/owner_opencode.rs");
    let multi_owner = include_str!("../src/bin/herder_native_stdio/owner_multi.rs");
    let native_opencode = concat!(
        include_str!("../src/bin/herder_native_stdio/owner_native_opencode.rs"),
        include_str!("../src/bin/herder_native_stdio/owner_native_opencode/port.rs"),
    );

    assert!(owner.contains("WorkflowApplication::open_jobs(&policy.db)?"));
    assert!(native_opencode.contains("WorkflowApplication::open_jobs(&policy.db)?"));
    assert!(native_opencode.contains(".with_workflow_jobs(Some(workflow_jobs.clone()))"));
    assert!(native_opencode.contains("(&policy.db, workflow_jobs, false),"));
    assert!(native_opencode.contains("wait_registration_automation"));
    assert!(owner.contains(".with_workflow_jobs(Some(workflow_jobs))"));
    assert!(owner.contains("with_caller_session(opened.owner.caller_session.clone())"));
    assert!(multi_owner.contains("fn register_route"));
    assert!(multi_owner.contains("self.by_session(&session)"));
}

#[test]
fn native_opencode_serves_workflows_and_starts_the_engine() {
    let owner = concat!(
        include_str!("../src/bin/herder_native_stdio/owner_native_opencode.rs"),
        include_str!("../src/bin/herder_native_stdio/owner_native_opencode/port.rs"),
    );
    assert!(owner.contains("open_workflow_host("));
    let host = include_str!("../src/bin/herder_native_stdio/owner_launch/workflow_host.rs");
    let publication = include_str!("../src/bin/herder_native_stdio/owner_multi/publication.rs");
    let (prepare, activation) = owner.split_once("let activate = move ||").unwrap();
    assert!(!prepare.contains("start_tick()"));
    assert!(activation.contains("workflows.attach_reads(reads)"));
    assert!(activation.contains("activate_workflows(&workflows)"));
    assert!(host.split_once("fn activate_workflows").unwrap().1.contains("application.start_tick()"));
    assert!(publication.find("self.replace(").unwrap() < publication.find("activate();").unwrap());
    assert!(owner.contains("self.workflows.call(identity, request).await"));
}
