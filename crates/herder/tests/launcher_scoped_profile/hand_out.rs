use super::*;
use serde_json::json;

#[test]
fn two_projects_share_one_subscription_across_models() {
    let f = Fixture::new_in(&std::env::temp_dir());
    let dir = f.root.join("channels");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("worker-models.json"), json!({
        "accountParallel":{"shared":1,"other":1},
        "sizes":{"S":["A","C"],"M":[["B","C"]]},
        "places":{"A":{"instance":"fake","model":"p/a"},"B":{"instance":"fake","model":"p/b"},
                  "C":{"instance":"fake","model":"q/c"}}
    }).to_string()).unwrap();
    fs::write(dir.join("worker-limits.json"), json!({"limits":{
        "p/a":{"accounts":{"shared":{}}},"p/b":{"accounts":{"shared":{}}},"q/c":{"accounts":{"other":{}}}
    }}).to_string()).unwrap();
    let (_server, mut owner, _) = start_opencode_fixture(&f);
    let mut call = |name: &str, args| call_opencode_fixture(&mut owner.0, name, args);
    for (topic, size) in [("alpha", "S"), ("beta", "M")] {
        call("goal_set", json!({"me":"lead","topic":topic,"cwd":f.root,"id":"one","text":"do it","size":size,"state":"open"}));
    }
    let list = call("goal_list", json!({"start":100}));
    let starts = list["start"].as_array().unwrap();
    assert_eq!(starts.len(), 2, "{list}");
    assert!(matches!(starts[0]["route"][0]["model"].as_str(), Some("p/a" | "p/b")), "{list}");
    assert_eq!(starts[1]["route"][0]["model"], "q/c", "{list}");
}

/// 29.12: Claude is 39 points behind its week and GPT 2, but Claude's 5-hour
/// window is at 75 %: that is kept for the owner's chats, so Astra gets it.
/// The ordering is not saved: the owner's file stays byte for byte.
#[test]
fn of_equals_the_hand_out_takes_the_week_furthest_behind_and_saves_nothing() {
    let f = Fixture::new_in(&std::env::temp_dir());
    let dir = f.root.join("channels");
    fs::create_dir(&dir).unwrap();
    let settings = json!({"sizes":{"M":[["Opus","Astra"]]},
        "places":{"Opus":{"instance":"fake","model":"c/opus"},"Astra":{"instance":"fake","model":"p/astra"}}}).to_string();
    fs::write(dir.join("worker-models.json"), &settings).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let week = 604_800_f64;
    let limit = |gone: f64, used: f64| json!({"remainingPercent":100. - used,"windowSize":1,"weekLeft":100. - used,"weekSize":1,
        "weekReset":now + ((1. - gone) * week) as i64,"weekPeriodSeconds":604_800});
    let mut opus = limit(0.9, 51.);
    opus["sessionUsed"] = json!(75.);
    opus["sessionReset"] = json!(now + 3600);
    fs::write(dir.join("worker-limits.json"), json!({"limits":{"c/opus":opus,"p/astra":limit(0.04, 2.)}}).to_string()).unwrap();
    let (_server, mut owner, _) = start_opencode_fixture(&f);
    let mut call = |name: &str, args| call_opencode_fixture(&mut owner.0, name, args);
    call("goal_set", json!({"me":"lead","topic":"alpha","cwd":f.root,"id":"one","text":"do it","size":"M","state":"open"}));
    let list = call("goal_list", json!({"start":1}));
    assert_eq!(list["start"][0]["route"][0]["model"], "p/astra", "{list}");
    assert_eq!(fs::read_to_string(dir.join("worker-models.json")).unwrap(), settings);
}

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

/// A real owner rejects initialize before it can create a session or send.
#[test]
fn hand_out_passes_over_owners_that_failed_to_start() {
    let host = Fixture::new();
    let dead = [Fixture::new(), Fixture::new()];
    for (i, fixture) in dead.iter().enumerate() {
        fixture.migrate_v4();
        let script = fixture.root.join("worker.py");
        fs::write(&script, r##"import json,os,sys
from pathlib import Path
home=Path(os.environ['HOME']); harness=os.environ['AHAP_HARNESS']
rows=home/'transcript'; cut=home/'cut'
for line in sys.stdin:
 r=json.loads(line); m=r['method']; p=r.get('params',{})
 chat={'id':'fixture-worker','harness':harness,'status':'idle','cwd':str(home)}
 if m=='initialize':
  if not (home/'ready').exists(): sys.exit(1)
  v={'harness':harness,'capabilities':{'methods':['init','createSession','getSession','listSessions','getSessionMessages','sendMessage'],'deliveryModes':['queue']}}
 elif m=='init':v=None
 elif m=='createSession':v=chat
 elif m=='getSession':v=chat
 elif m=='listSessions':v=[chat]
 elif m=='getSessionMessages':
  if rows.exists() and not cut.exists():
   cut.touch()
   sys.exit(1)
  v=json.loads(rows.read_text()) if rows.exists() else []
 elif m=='sendMessage':
  o=p['options']
  with (home/'sent').open('a') as log:log.write('send\n')
  rows.write_text(json.dumps([
   {'id':'msg_Input','role':'user','text':o['message']},
   {'id':'msg_Answer','role':'assistant','endTurn':True,'completionStatus':'finished_successfully',
    'text':'{"outcome":"done","result":"checked by fixture","checked":"no_code"}'}]))
  v={'ok':True,'admitted':True,'nativeInputMessageId':'msg_Input','inputId':o['inputId']}
 else:raise AssertionError(m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"##).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&fixture.profile, json!({
            "database":fixture.db,"gate":fixture.gate,"generation":"generation","owner":{
                "kind":"codex","principal":"owner","node":"local","instance":format!("dead-{i}"),
                "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":script,
                "code_home":fixture.root,"cwd":fixture.root
            }
        }).to_string()).unwrap();
    }
    let channels = host.root.join("channels");
    fs::create_dir(&channels).unwrap();
    fs::write(channels.join("worker-models.json"), json!({
        "sizes":{"S":["First","Second"]},
        "places":{"First":{"instance":"dead-0","model":"test/a"},"Second":{"instance":"dead-1"}}
    }).to_string()).unwrap();
    let (_server, mut owner, _) =
        start_opencode_fixture_with_owners(&host, "ses_Interrupted", &[&dead[0], &dead[1]]);
    let mut call = |name: &str, args| call_opencode_fixture(&mut owner.0, name, args);
    call("goal_set", json!({"me":"lead","topic":"plan","cwd":host.root,
        "id":"one","text":"do it","size":"S","state":"open"}));
    let run = run_hand_out(&mut call, json!({}), |_| {});
    assert_eq!(run["result"], json!([{"id":"one","outcome":"unsent"}]), "{run}");
    let list = call("goal_list", json!({"topic":"plan"}));
    let item = &list["tasks"][0];
    assert_eq!(item["state"], "open", "{item}");
    assert_eq!(item["resting"].as_array().unwrap().len(), 2, "{item}");
    let log = channels.join("topics/plan.jsonl");
    let journal = fs::read_to_string(&log).unwrap();
    for place in ["dead-0/test/a", "dead-1"] {
        assert!(journal.contains(place), "the route did not reach {place}: {journal}");
    }
    for pass in 1..=2 {
        let run = run_hand_out(&mut call, json!({"lookMs":100 + pass}), |_| {});
        assert_eq!(run["result"], json!([]), "{run}");
    }
    let journal = fs::read_to_string(&log).unwrap();
    for instance in ["dead-0", "dead-1"] {
        let letters = journal.lines().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|row| row["tag"] == "important" && row["text"].as_str().is_some_and(|text|
                text.starts_with(&format!("{instance}: adapter unavailable")))).count();
        assert_eq!(letters, 1, "{journal}");
    }

    // Only the second place recovers. Observe route admission, rather than
    // assuming a particular scheduler tick or restarting herder.
    fs::write(dead[1].root.join("ready"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(200);
    loop {
        let list = call("goal_list", json!({"topic":"plan","start":100}));
        if list["start"].as_array().is_some_and(|rows| !rows.is_empty()) {
            break;
        }
        assert!(Instant::now() < deadline, "the route never left its rest window: {list}");
        thread::sleep(Duration::from_millis(500));
    }
    let run = run_hand_out(&mut call, json!({"lookMs":111}), |_| {});
    assert_eq!(run["result"], json!([{"id":"one","outcome":"done"}]), "{run}");
    assert!(dead[1].root.join("cut").exists());
    let sent = fs::read_to_string(dead[1].root.join("sent")).unwrap();
    assert_eq!(sent.lines().count(), 1, "{sent}");

}

/// A route of one Dot (a member of the mail bound in "roadmap"), then a model
/// place that does not exist. Short member limits come as named run args.
fn with_a_dot(f: &Fixture) {
    let models = json!({"sizes":{"S":["Dot","Nobody"]},
        "places":{"Dot":{"members":["pro100-dot"]},"Nobody":{"instance":"no-such-instance","model":"none"}}});
    fs::create_dir(f.root.join("channels")).unwrap();
    fs::write(f.root.join("channels/worker-models.json"), models.to_string()).unwrap();
}

fn run_hand_out(call: &mut dyn FnMut(&str, serde_json::Value) -> serde_json::Value, args: serde_json::Value,
    mut meanwhile: impl FnMut(&mut dyn FnMut(&str, serde_json::Value) -> serde_json::Value)) -> serde_json::Value {
    let source = include_str!("../../workflows/hand-out.ts");
    call("workflow_save", json!({"name":"hand-out","source":source,"triggers":[]}));
    let started = call("workflow_run", json!({"name":"hand-out","args":args.to_string()}));
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let run = call("workflow_status", json!({"run_id":started["run_id"]}))["run"].clone();
        if matches!(run["state"].as_str(), Some("completed" | "failed")) || Instant::now() > deadline {
            return run;
        }
        meanwhile(&mut *call);
        thread::sleep(Duration::from_millis(100));
    }
}

fn letters_to_the_dot(f: &Fixture, tag: &str) -> usize {
    let file = fs::read_to_string(f.root.join("channels/topics/roadmap.jsonl")).unwrap();
    file.lines().map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row["to"] == json!(["pro100-dot"]) && row["tag"] == tag).count()
}

#[test]
fn a_dot_gets_the_item_by_one_letter_and_closes_it() {
    let f = Fixture::new_in(&std::env::temp_dir());
    with_a_dot(&f);
    let (_server, mut owner, _) = start_opencode_fixture(&f);
    let mut call = |name: &str, args| call_opencode_fixture(&mut owner.0, name, args);
    call("mailbox_join", json!({"topic":"roadmap","me":"pro100-dot","session":"session:pro100-dot"}));
    call("goal_set", json!({"me":"lead","topic":"plan","cwd":f.root,"id":"one","text":"Fix hand_out.rs startable","size":"S","state":"open"}));
    let mut said = 0;
    let run = run_hand_out(&mut call, json!({"lookMs":100}), |call| {
        let item = call("goal_list", json!({"topic":"plan"}))["tasks"][0].clone();
        if item["assignee"] != "pro100-dot" || said == 2 { return; }
        // The Dot does what the letter says: active, then done with the result.
        let state = if said == 0 { json!({"state":"active"}) } else { json!({"state":"done","note":"checked by hand"}) };
        let mut args = json!({"me":"pro100-dot","topic":"plan","id":"one"});
        args.as_object_mut().unwrap().extend(state.as_object().unwrap().clone());
        call("goal_set", args);
        said += 1;
    });
    assert_eq!(run["result"], json!([{"id":"one","outcome":"done"}]), "{run}");
    let item = call("goal_list", json!({"topic":"plan","all":true}))["tasks"][0].clone();
    assert_eq!(item["state"], "done", "{item}");
    assert!(item["note"].as_str().unwrap().contains("checked by hand"), "{item}");
    assert_eq!(letters_to_the_dot(&f, "important"), 1, "exactly one letter, in the topic where the Dot is bound");
}

#[test]
fn a_silent_dot_gives_the_item_to_the_next_place() {
    let f = Fixture::new_in(&std::env::temp_dir());
    with_a_dot(&f);
    let (_server, mut owner, _) = start_opencode_fixture(&f);
    let mut call = |name: &str, args| call_opencode_fixture(&mut owner.0, name, args);
    call("mailbox_join", json!({"topic":"roadmap","me":"pro100-dot","session":"session:pro100-dot"}));
    call("goal_set", json!({"me":"lead","topic":"plan","cwd":f.root,"id":"one","text":"Fix hand_out.rs startable","size":"S","state":"open"}));
    let run = run_hand_out(&mut call, json!({"takeMs":300,"lookMs":100}), |_| {});
    // The model place does not exist, so nobody answers there either.
    assert_eq!(run["result"], json!([{"id":"one","outcome":"lost"}]), "{run}");
    let file = fs::read_to_string(f.root.join("channels/topics/plan.jsonl")).unwrap();
    let rows: Vec<serde_json::Value> = file.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let given = rows.iter().position(|row| row["assignee"] == "pro100-dot").expect(&file);
    let back = rows.iter().position(|row| row["from"].as_str().is_some_and(|from| from.starts_with("herder-hands-"))
        && row["note"].as_str().is_some_and(|note| note.contains("pro100-dot did not take it"))).expect(&file);
    assert!(given < back, "{file}");
    assert_eq!((letters_to_the_dot(&f, "important"), letters_to_the_dot(&f, "log")), (1, 1), "the request, then that it went on");
    let item = call("goal_list", json!({"topic":"plan"}))["tasks"][0].clone();
    assert_eq!((&item["state"], &item["assignee"]), (&json!("blocked"), &json!("lead")), "{item}");
}

/// The run id of full length writes the letters and the item id is long: the
/// Dot still gets its letter, its reminder and the letter that it went on.
#[test]
fn a_long_item_of_a_full_run_id_gets_letter_reminder_and_late_letter() {
    let f = Fixture::new_in(&std::env::temp_dir());
    with_a_dot(&f);
    let (_server, mut owner, _) = start_opencode_fixture(&f);
    let mut call = |name: &str, args| call_opencode_fixture(&mut owner.0, name, args);
    call("mailbox_join", json!({"topic":"roadmap","me":"pro100-dot","session":"session:pro100-dot"}));
    let id = format!("hand-out-letter-nonce-{}", "x".repeat(100));
    call("goal_set", json!({"me":"lead","topic":"plan","cwd":f.root,"id":id,"text":"Fix hand_out.rs startable","size":"S","state":"open"}));
    let mut took = false;
    let run = run_hand_out(&mut call, json!({"quietMs":4000,"lookMs":100}), |call| {
        let item = call("goal_list", json!({"topic":"plan"}))["tasks"][0].clone();
        if took || item["assignee"] != "pro100-dot" { return; }
        // The Dot takes the item, then says nothing more.
        call("goal_set", json!({"me":"pro100-dot","topic":"plan","id":id,"state":"active"}));
        took = true;
    });
    assert_eq!(run["result"], json!([{"id":id,"outcome":"lost"}]), "{run}");
    let file = fs::read_to_string(f.root.join("channels/topics/roadmap.jsonl")).unwrap();
    let writer = file.lines().map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|row| row["to"] == json!(["pro100-dot"])).expect(&file)["from"].as_str().unwrap().to_owned();
    assert!(writer.starts_with("herder-hands-") && writer.len() >= 81, "a full run id writes: {writer}");
    assert_eq!((letters_to_the_dot(&f, "important"), letters_to_the_dot(&f, "log")), (2, 1),
        "the letter, its reminder and that it went on: {file}");
}

#[test]
fn shared_item_title_round_trips_through_goal_set_and_goal_list() {
    let f = Fixture::new_in(&std::env::temp_dir());
    let (_server, mut owner, _) = start_opencode_fixture(&f);
    let mut call = |name: &str, args| call_opencode_fixture(&mut owner.0, name, args);
    call("goal_set", json!({"me":"lead","topic":"plan","id":"new","text":"Worker text","title":"Починить доску","state":"open"}));
    call("goal_set", json!({"me":"lead","topic":"plan","id":"old","text":"Legacy text","state":"open"}));
    call("goal_set", json!({"me":"lead","topic":"plan","id":"new","note":"Progress"}));
    let list = call("goal_list", json!({"topic":"plan"}));
    let tasks = list["tasks"].as_array().unwrap();
    let new = tasks.iter().find(|t| t["id"] == "new").unwrap();
    let old = tasks.iter().find(|t| t["id"] == "old").unwrap();
    assert_eq!(new["title"], "Починить доску");
    assert_eq!(new["text"], "Worker text");
    assert!(old.get("title").is_none());
    assert_eq!(old["text"], "Legacy text");
}
