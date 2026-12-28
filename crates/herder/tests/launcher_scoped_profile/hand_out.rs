use super::*;
use serde_json::json;
use std::{
    thread,
    time::{Duration, Instant},
};

/// The hand-out reads and changes herder's own list inside the engine, not
/// through a relay. Its only place does not exist, so nobody answers and the
/// item goes back to its author.
#[test]
fn the_hand_out_works_on_the_shared_list_itself() {
    let f = Fixture::new_in(&std::env::temp_dir());
    let models = json!({"sizes":{"S":["Off","Nobody"]},"off":["Off"],
        "projects":{"manual":{"folder":f.root,"handOut":false}},
        "places":{"Off":{"instance":"disabled"},"Nobody":{"instance":"no-such-instance","model":"none"}}});
    fs::create_dir(f.root.join("channels")).unwrap();
    fs::write(f.root.join("channels/worker-models.json"), models.to_string()).unwrap();
    let (_server, mut owner, _) = start_opencode_fixture(&f);
    let mut call = |name: &str, args| call_opencode_fixture(&mut owner.0, name, args);
    let filed = call("goal_set", json!({"me":"lead","topic":"plan","cwd":f.root,"id":"one","text":"do it","size":"S","state":"open"}));
    assert_eq!(filed["task"]["standing"], "free", "{filed}");
    call("goal_set", json!({"me":"lead","topic":"plan","id":"one","note":"still ready"}));
    let manual = call("goal_set", json!({"me":"lead","topic":"manual","id":"two","text":"wait","size":"S","state":"open"}));
    assert!(manual["task"]["notStarted"].as_str().unwrap().contains("off"));
    assert_eq!(call("goal_list", json!({"topic":"manual","start":100}))["start"][0]["id"], "two");
    let list = call("goal_list", json!({"start":100}));
    let starts = list["start"].as_array().unwrap();
    assert_eq!(starts.len(), 1, "{list}");
    assert_eq!(starts[0]["folder"], json!(f.root));
    assert_eq!(starts[0]["topic"], "plan");
    assert_eq!(starts[0]["route"], json!([{"instance":"no-such-instance","model":"none"}]));
    // The same source without its schedule, so that only this run takes the item.
    let source = include_str!("../../workflows/hand-out.ts");
    call("workflow_save", json!({"name":"hand-out","source":source,"triggers":[]}));
    let started = call("workflow_run", json!({"name":"hand-out","args":"{}"}));
    let deadline = Instant::now() + Duration::from_secs(20);
    let run = loop {
        let run = call("workflow_status", json!({"run_id":started["run_id"]}))["run"].clone();
        if matches!(run["state"].as_str(), Some("completed" | "failed")) || Instant::now() > deadline {
            break run;
        }
        thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(run["result"], json!([{"id":"one","outcome":"lost"}]), "{run}");
    let list = call("goal_list", json!({"topic":"plan"}));
    let item = &list["tasks"][0];
    assert_eq!((&item["state"], &item["assignee"]), (&json!("blocked"), &json!("lead")), "{list}");
}
