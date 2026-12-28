use super::*;
use serde_json::json;

#[test]
fn starting_a_local_item_lists_its_project_once_and_survives_settings_errors() {
    let f = Fixture::new();
    let worktree = f.root.join("linked");
    fs::create_dir(&worktree).unwrap();
    fs::write(worktree.join(".git"), format!("gitdir: {}/.git/worktrees/linked\n", f.root.display())).unwrap();
    let dir = f.root.join(".config/openchamber");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("settings.json");
    let original = json!({"projects":[{"id":"other","path":"/other"}],"unknown":{"keep":true}});
    fs::write(&file, original.to_string()).unwrap();
    fs::create_dir(f.root.join("channels")).unwrap();
    fs::write(f.root.join("channels/worker-models.json"), json!({"sizes":{"S":["Here"]},
        "places":{"Here":{"instance":"native-opencode"}}}).to_string()).unwrap();
    let (_server, mut owner, _) = start_opencode_fixture(&f);
    call_opencode_fixture(&mut owner.0, "goal_set", json!({"me":"lead","topic":"plan","cwd":worktree,
        "id":"one","text":"do it","size":"S","state":"open"}));
    let mut start = || {
        let answer = call_opencode_fixture(&mut owner.0, "goal_list", json!({"start":1}));
        assert_eq!(answer["start"][0]["id"], "one", "{answer}");
    };
    start();
    let first = fs::read(&file).unwrap();
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    let mut settings: serde_json::Value = serde_json::from_slice(&first).unwrap();
    let added = settings["projects"].as_array_mut().unwrap().pop().unwrap();
    assert_eq!(added["path"], json!(f.root));
    assert_eq!(added["label"], "plan");
    assert_eq!(settings, original);
    start();
    assert_eq!(fs::read(&file).unwrap(), first);
    settings["removedProjectIds"] = json!([added["id"]]);
    let lock = dir.join("settings.json.lock");
    for (body, busy) in [(settings.to_string(), false), (original.to_string(), true), ("{".into(), false)] {
        fs::write(&file, &body).unwrap();
        if busy { fs::write(&lock, "held").unwrap(); }
        start();
        assert_eq!(fs::read_to_string(&file).unwrap(), body);
        if busy { fs::remove_file(&lock).unwrap(); }
    }
}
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
    for n in 0..5 {
        call("project_memory_write", json!({"me":"lead","topic":"lessons","id":format!("l{n}"),"kind":"lesson",
            "text":format!("rule {n}"),"source":"fixture"}));
    }
    let list = call("goal_list", json!({"start":100}));
    let read = list["start"][0]["prompt"].as_str().unwrap().matches("- rule ").count();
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
    assert!(item.get("trial").is_none(), "agents do not read it: {item}");
    let file = fs::read_to_string(f.root.join("channels/topics/plan.jsonl")).unwrap();
    let trials: Vec<serde_json::Value> = file.lines().map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["trial"].clone())
        .filter(|trial| !trial.is_null()).collect();
    assert_eq!(trials.len(), 2, "taken and answered: {file}");
    let count = |half: &str| trials[0][half].as_array().unwrap().len();
    assert_eq!((count("with"), count("with") + count("without")), (read, 5), "what the prompt said is written down");
    assert!(trials[1].get("startedMs").is_none() && trials[1].get("finished").is_none(), "{file}");
    assert_eq!((&item["state"], &item["assignee"]), (&json!("blocked"), &json!("lead")), "{list}");
}
