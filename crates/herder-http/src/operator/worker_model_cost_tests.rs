use super::*;
use herder::application::{
    automation_jobs::JobRegistry,
    coordination::{goals, mailbox},
};

#[test]
fn item_cost_cache_expires_at_its_ttl() {
    let now = Instant::now();
    let cached = (now, json!({"gpt-6.2-sol": 2.}));
    assert_eq!(cached_costs(None, now), None);
    assert_eq!(
        cached_costs(Some(&cached), now + ITEM_COST_TTL - Duration::from_secs(1)),
        Some(&cached.1)
    );
    assert_eq!(cached_costs(Some(&cached), now + ITEM_COST_TTL), None);
}

#[test]
fn item_costs_come_only_from_a_successful_results_reply() {
    let costs = json!({"gpt-6.2-sol": 2.});
    let results = json!({"results":{"finishedMediumUsd":costs}});
    assert_eq!(
        extract_item_costs(Some(CallToolResult::structured(results.clone()))),
        costs
    );
    assert_eq!(
        extract_item_costs(Some(CallToolResult::structured_error(results))),
        Value::Null
    );
    assert_eq!(
        extract_item_costs(Some(CallToolResult::structured(json!({"tasks":[]})))),
        Value::Null
    );
    assert_eq!(extract_item_costs(None), Value::Null);
}

#[test]
fn item_cost_request_reaches_the_real_goal_list_results_handler() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let jobs = JobRegistry::open(dir.path().join("jobs.json")).unwrap();
    let context = mailbox::Context::now("test".into()).unwrap();
    let request = item_cost_request().unwrap();
    assert_eq!(request.access, catalog::Access::Read);
    let catalog::Request::Coordination { name, arguments } = request.request else {
        panic!("expected a coordination request");
    };
    let reply = goals::call(&store, name, arguments, &context, Some(&jobs), &|_| None).unwrap();
    // With no completed items, the results handler returns an empty object, not a brief tree.
    assert_eq!(
        extract_item_costs(Some(CallToolResult::structured(reply))),
        json!({})
    );
}
