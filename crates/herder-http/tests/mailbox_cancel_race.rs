#![cfg(unix)]
use herder::application::coordination::{
    channel_store::ChannelStore,
    mailbox::{self, Context},
};
use serde_json::{Value, json};

#[test]
fn stale_handout_cannot_revive_a_cancelled_goal() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let ctx = Context::now("mcp:test".into()).unwrap();
    let call = |mut args: Value| {
        args["topic"] = "synthetic-project".into();
        mailbox::call(&store, "goal_set", args, &ctx).unwrap()
    };
    let id = "synthetic-item";
    let hands = "herder-hands-job-synthetic";
    call(json!({"me":"author","id":id,"text":"synthetic work","state":"open","size":"M"}));
    call(json!({"me":hands,"id":id,"state":"active","assignee":hands}));
    let cancelled = call(json!({"me":"author","id":id,"state":"cancelled","assignee":"","note":"Withdrawn"}));
    assert_eq!(cancelled["task"]["state"], "cancelled");
    // The automatic router may have been awaiting a classification when the author cancelled.
    let stale = call(json!({"me":hands,"id":id,"state":"open","assignee":"","note":"Router kind has no free place; the next pass tries again."}));
    assert_eq!(stale["task"]["state"], "cancelled", "{stale}");
    assert_eq!(stale["changed"], false, "{stale}");
    assert_eq!(stale["task"]["note"], "Withdrawn", "{stale}");
    let late_assignment = call(json!({"me":"worker","id":id,"state":"open","assignee":"worker","unlessCancelled":true}));
    assert_eq!(late_assignment["task"]["state"], "cancelled", "{late_assignment}");
    assert!(late_assignment["task"]["assignee"].is_null());
    let late_wait = call(json!({"me":hands,"id":id,"state":"open","assignee":"","due":"2027-01-03","note":"GitHub compiles its draft PR","unlessCancelled":true}));
    assert_eq!(late_wait["task"]["note"], "Withdrawn", "{late_wait}");
    assert!(late_wait["task"]["due"].is_null());
    // An ordinary explicit reopening by the author still works.
    let reopened = call(json!({"me":"author","id":id,"state":"open","assignee":"","note":"Explicitly reopened"}));
    assert_eq!(reopened["task"]["state"], "open");
}
