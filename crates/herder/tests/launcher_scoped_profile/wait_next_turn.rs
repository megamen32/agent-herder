use super::*;
use serde_json::json;
use std::{thread, time::{Duration, Instant}};

#[test]
fn idle_codex_wait_survives_restart_and_wakes_once_for_next_turn() {
    let f = Fixture::new_in(&std::env::temp_dir());
    let profile = codex_fixture_profile(&f, "fake-thread");
    fs::write(&f.profile, profile.to_string()).unwrap();
    let fake = f.root.join("fake-codex");
    let script = fs::read_to_string(&fake).unwrap().replace(
        "  for turn in turns:",
        "  if p['threadId']=='dependency':\n   turns=[{'id':'old','status':'completed','items':[{'type':'userMessage'}]}]\n   if os.path.exists(os.path.join(home,'next-completed')):turns.insert(0,{'id':'next','status':'completed','items':[{'type':'userMessage'}]})\n  for turn in turns:",
    ).replace("'id':'fake-thread','status':", "'id':p['threadId'],'status':");
    fs::write(&fake, script).unwrap();
    fs::write(f.root.join("sent"), "1").unwrap();
    let mut owner = FixtureChild(launch_recovery_owner(&f));
    let mut register = |native: &str| {
        let result = call_opencode_fixture(&mut owner.0, "session_register", json!({
            "instance_ref":"codex-test","native_session_id":native,
            "request_key":format!("register-{native}")
        }));
        assert!(result["session_ref"].is_string(), "{result}");
        result["session_ref"].clone()
    };
    let parent = register("fake-thread");
    let dependency = register("dependency");
    let armed = call_opencode_fixture(&mut owner.0, "wait_register", json!({
        "session_ref":parent,"request_key":"next-turn",
        "kind":{"kind":"session","session_ref":dependency},"wake_message":"next done"
    }));
    assert_eq!(armed["status"], "armed", "{armed}");
    let args = json!({"rule_ref":armed["rule_ref"]});
    thread::sleep(Duration::from_secs(3));
    let idle = call_opencode_fixture(&mut owner.0, "automation_get", args.clone());
    assert_eq!(idle["status"], "armed", "{idle}");
    assert!(!f.root.join("turn-efforts").exists());
    stop_opencode_fixture_owner(owner);
    fs::write(f.root.join("next-completed"), "").unwrap();
    let mut owner = FixtureChild(launch_recovery_owner(&f));
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let state = call_opencode_fixture(&mut owner.0, "automation_get", args.clone());
        if state["status"] == "confirmed" {
            assert_eq!(state["dependencies"][0]["completion"]["turn_id"], "next", "{state}");
            break;
        }
        assert!(Instant::now() < deadline, "{state}");
        thread::sleep(Duration::from_millis(100));
    }
    thread::sleep(Duration::from_secs(3));
    assert_eq!(fs::read_to_string(f.root.join("turn-efforts")).unwrap().lines().count(), 1);
    stop_opencode_fixture_owner(owner);
}
