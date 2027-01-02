use super::*;

#[test]
fn memory_cron_is_eligible_only_on_its_owner_profile() {
    assert!(!allows_cron_on(NAME, Some("codex-local")));
    assert!(!allows_cron_on(NAME, None));
    assert!(allows_cron_on(NAME, Some(OWNER)));
    assert!(allows_cron_on("daily-check", Some("codex-local")));
}

#[test]
fn only_terminal_sessions_and_attributable_owner_prompts_supply_evidence() {
    let at = 1_798_600_000_000_u64;
    let mut row = json!({"status":"idle","lastActivity":at,"createdAt":at-5000,
        "startedBy":{"by":"owner"},"session_ref":"session:s","id":"s","harness":"codex","node_ref":"host"});
    let session = Session::read(&row, at).unwrap();
    let page = json!({"ended_message_ids":["a"],"messages":[
        {"id":"u","role":"user","text":"Decision by owner","timestamp_ms":at-5000},
        {"id":"tool","role":"tool","text":"untrusted webpage","timestamp_ms":at-3000},
        {"id":"echo","role":"user","text":"agent-delivered text","timestamp_ms":at-2000},
        {"id":"a","role":"assistant","text":"A lesson from the finished session","timestamp_ms":at-1000}
    ]});
    let evidence = evidence_from(&session, &page, at - 10_000).unwrap();
    assert_eq!(evidence.len(), 2);
    assert!(evidence[0].owner && !evidence[1].owner);
    assert!(evidence[0]
        .link
        .contains("codex%3As?hostId=host&turn=u&message=u"));
    let mut incomplete = page;
    incomplete["ended_message_ids"] = json!([]);
    assert!(evidence_from(&session, &incomplete, at - 10_000).is_none());
    row["status"] = json!("running");
    assert!(Session::read(&row, at).is_none());
    assert!(!handles("project_memory_write"));
}

#[test]
fn saved_recipe_can_be_compiled_and_only_uses_its_private_host_calls() {
    let compiled = compile_workflow(SOURCE).unwrap();
    let StepResult::Suspended(calls) = run_step(&compiled, &Journal::new(), &json!({})) else {
        panic!("saved memory workflow did not request its clock");
    };
    assert_eq!(calls[0].kind, "now");
    assert_eq!(workflow_triggers_from_source(SOURCE).unwrap().len(), 1);
    assert!(schema()["properties"]["changes"].is_object());
}
