use super::*;
use herder::workflows::WorkflowApplication;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// Exercise the real AHAP FastAgent runner, with only the model CLI replaced.
#[test]
fn trusted_owner_other_ahap_types_fast_agent_workflow_survives_restart_and_runs_on_schedule() {
    let f = Fixture::new();
    f.migrate_v4();
    let cli = f.root.join("fast-agent");
    fs::write(
        &cli,
        r#"#!/usr/bin/python3
import json,pathlib,sys,time,uuid
def arg(key): return sys.argv[sys.argv.index(key) + 1]
home = pathlib.Path(arg('--home'))
assert arg('--model') == 'fixture-model'
with (home/'turns').open('a') as log: print('sent', file=log)
deadline = time.monotonic() + 30
while not (home/'release').exists():
    if time.monotonic() >= deadline: sys.exit('fixture was not released')
    time.sleep(.02)
sid = str(uuid.uuid4())
session = home/'sessions'/sid
session.mkdir(parents=True)
record = json.dumps({'session_id': sid})
(session/'session.json').write_text(record)
pathlib.Path(arg('--trajectory-output')).write_text(record)
print('fixture answer')
"#,
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&f.profile, json!({
        "database":f.db,"gate":f.gate,"generation":"generation","owner":{
            "kind":"fast-agent","principal":"owner","node":"local","instance":"fast-agent-local",
            "executable":fs::canonicalize(env!("CARGO_BIN_EXE_herder_native_stdio")).unwrap(),
            "code_home":f.root,"cwd":f.root,"restrict_cwd":false,
            "ahap_env":{"FAST_AGENT_HOME":f.root,"FAST_AGENT_BIN":cli}
        }
    }).to_string()).unwrap();

    let source = "export default async function main() { return await ask('fixture work', {model:'fixture-model', questions:false}); }";
    let mut owner = start_owner(&f);
    let saved = call_opencode_fixture(
        &mut owner.0,
        "workflow_save",
        json!({
            "name":"only-fast-agent","source":source
        }),
    );
    assert_eq!(saved["workflow"]["name"], "only-fast-agent", "{saved}");
    let manual = call_opencode_fixture(
        &mut owner.0,
        "workflow_run",
        json!({
            "name":"only-fast-agent","args":{}
        }),
    );
    let id = manual["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{manual}"));

    // Restart only after the send receipt reached the run journal, with the
    // worker held by the release file so it cannot complete before the restart.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let job = WorkflowApplication::read_job(&f.db, id).unwrap().unwrap();
        let admitted = job
            .result
            .as_ref()
            .and_then(|r| r["dispatch"].as_object())
            .is_some_and(|calls| calls.values().any(|call| call["turn_id"].is_string()));
        if admitted {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no durable turn receipt: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    stop_opencode_fixture_owner(owner);
    let mut owner = start_owner(&f);
    fs::write(f.root.join("release"), "").unwrap();
    assert_finished(&mut owner.0, id);
    assert_eq!(fs::read_to_string(f.root.join("turns")).unwrap(), "sent\n");

    let saved = call_opencode_fixture(
        &mut owner.0,
        "workflow_save",
        json!({
            "name":"only-fast-agent","source":source,"triggers":[{"cron":"0 0 * * *"}]
        }),
    );
    assert_eq!(saved["workflow"]["name"], "only-fast-agent", "{saved}");
    stop_opencode_fixture_owner(owner);
    let path = f.db.with_extension("workflows.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let schedule = state["herder_workflows_v2"]["automations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|schedule| schedule["workflow"] == "only-fast-agent")
        .unwrap();
    // Make the saved schedule due while Herder is offline; admission is still
    // exclusively by Herder's real scheduler, not by a Run request.
    schedule["next_fire_at_ms"] = json!(1);
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let mut owner = start_owner(&f);
    let deadline = Instant::now() + Duration::from_secs(15);
    let scheduled = loop {
        let state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let schedule = state["herder_workflows_v2"]["automations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|schedule| schedule["workflow"] == "only-fast-agent")
            .unwrap();
        if let Some(run) = schedule["last_run_id"].as_str() {
            assert_eq!(schedule["last_fired_at_ms"], 1, "{schedule}");
            break run.to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "schedule was not admitted: {schedule}"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_ne!(scheduled, id);
    assert_finished(&mut owner.0, &scheduled);
    let list = call_opencode_fixture(&mut owner.0, "job_list", json!({"limit":20}));
    let jobs = list["jobs"].as_array().unwrap_or_else(|| panic!("{list}"));
    for expected in [id, scheduled.as_str()] {
        assert_eq!(
            jobs.iter().filter(|job| job["id"] == expected).count(),
            1,
            "{list}"
        );
    }
    assert_eq!(
        fs::read_to_string(f.root.join("turns")).unwrap(),
        "sent\nsent\n"
    );
    stop_opencode_fixture_owner(owner);
}

/// A systemd stop kills the worker's helper and its CLI, not just the Herder
/// process that owns the workflow. Cover both sides of the native confirmation.
#[test]
fn trusted_owner_other_ahap_types_fast_agent_hand_out_survives_cgroup_cut() {
    for confirmed in [true, false] {
        let f = Fixture::new();
        f.migrate_v4();
        let cli = f.root.join("fast-agent");
        fs::write(&cli, r#"#!/usr/bin/python3
import json, os, pathlib, signal, sys, time
args = sys.argv
def arg(key): return args[args.index(key) + 1]
home = pathlib.Path(arg('--home'))
prompt = pathlib.Path(arg('--prompt-file'))
sid = 'native-original'
def wait_for(ready):
    deadline = time.monotonic() + 30
    while home.is_dir() and time.monotonic() < deadline:
        if ready(): return
        time.sleep(.02)
    sys.exit('fixture did not reach its barrier')

resumed = '--resume' in args
with (home/'turns').open('a') as log:
    print('resumed' if resumed else 'sent', file=log)
if not resumed:
    def recorded():
        row = json.loads((prompt.parent/'session').read_text())
        return (row.get('process') or {}).get('pid') == os.getpid()
    wait_for(recorded)
    if (home/'confirmed').exists():
        native = home/'sessions'/sid
        native.mkdir(parents=True)
        (native/'session.json').write_text(json.dumps({'session_id': sid}))
        if '--atif2-output' in args:
            output = pathlib.Path(arg('--atif2-output'))
            assert output.parent.stat().st_mode & 0o077 == 0
            journal = output.with_name(output.name.removesuffix('.atif.jsonl') + '.atif-e.jsonl')
            journal.write_text(json.dumps({
                'type': 'meta', 'meta': {'document_type': 'events', 'schema_version': 'ATIF-v2.0'}
            }) + '\n' + json.dumps({
                'type': 'event', 'session_id': sid,
                'event': {'session': {'extensions': {'ai.fast-agent': {'producer': {'name': 'fast-agent'}}}}}
            }) + '\n')
    parent = os.getppid()
    (home/'ready').touch()
    wait_for(lambda: (home/'cut').exists())
    assert parent > 1 and parent == os.getppid()
    os.kill(parent, signal.SIGKILL)
    os.kill(os.getpid(), signal.SIGKILL)

assert arg('--resume') == sid
assert 'Continue where you left off' in prompt.read_text()
pathlib.Path(arg('--trajectory-output')).write_text(json.dumps({'session_id': sid}))
print(json.dumps({'outcome': 'done', 'result': 'fixture resumed the original run', 'checked': 'no_code'}))
"#).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&f.profile, json!({
            "database":f.db,"gate":f.gate,"generation":"generation","owner":{
                "kind":"fast-agent","principal":"owner","node":"local","instance":"fast-agent-local",
                "executable":fs::canonicalize(env!("CARGO_BIN_EXE_herder_native_stdio")).unwrap(),
                "code_home":f.root,"cwd":f.root,"restrict_cwd":false,
                "ahap_env":{"FAST_AGENT_HOME":f.root,"FAST_AGENT_BIN":cli}
            }
        }).to_string()).unwrap();
        if confirmed {
            fs::write(f.root.join("confirmed"), "").unwrap();
        }
        let channels = f.root.join("channels");
        fs::create_dir(&channels).unwrap();
        fs::write(
            channels.join("worker-models.json"),
            json!({
                "sizes":{"S":["Fast"]},
                "places":{"Fast":{"instance":"fast-agent-local","model":"fixture-model"}}
            })
            .to_string(),
        )
        .unwrap();
        let mut owner = start_owner(&f);
        let mut call = |method, args| call_opencode_fixture(&mut owner.0, method, args);
        let filed = call(
            "goal_set",
            json!({
                "me":"lead","topic":"plan","cwd":f.root,"id":"one","text":"fixture item","size":"S","state":"open"
            }),
        );
        assert_eq!(filed["task"]["state"], "open", "{filed}");
        let saved = call(
            "workflow_save",
            json!({
                "name":"hand-out","source":include_str!("../../workflows/hand-out.ts"),"triggers":[]
            }),
        );
        assert_eq!(saved["workflow"]["name"], "hand-out", "{saved}");
        let started = call("workflow_run", json!({"name":"hand-out","args":"{}"}));
        let id = started["run_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{started}"));

        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let job = WorkflowApplication::read_job(&f.db, id).unwrap().unwrap();
            let admitted = job
                .result
                .as_ref()
                .and_then(|r| r["dispatch"].as_object())
                .is_some_and(|calls| calls.values().any(|call| call["turn_id"].is_string()));
            if admitted && f.root.join("ready").exists() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the native turn never started: {job:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        stop_opencode_fixture_owner(owner);
        fs::write(f.root.join("cut"), "").unwrap();
        let mut owner = start_owner(&f);
        let mut call = |method, args| call_opencode_fixture(&mut owner.0, method, args);
        let awaited = call(
            "wait_await",
            json!({
                "target":{"kind":"workflow_run","run_id":id},"timeout_ms":20000
            }),
        );
        assert_eq!(awaited["run_state"], "completed", "{awaited}");
        let list = call("goal_list", json!({"topic":"plan","all":true}));
        let item = &list["tasks"][0];
        let calls = fs::read_to_string(f.root.join("turns")).unwrap();
        if confirmed {
            assert_eq!(item["state"], "done", "{item}");
            assert_eq!(calls, "sent\nresumed\n");
        } else {
            assert_eq!(item["state"], "open", "{item}");
            let ready = call("goal_list", json!({"topic":"plan","start":100}));
            assert_eq!(ready["start"][0]["id"], "one", "{ready}");
            assert!(
                ready["start"][0]["prompt"]
                    .as_str()
                    .unwrap()
                    .contains("existing worktree"),
                "{ready}"
            );
            assert_eq!(calls, "sent\n");
        }
        let trail = fs::read_to_string(channels.join("topics/plan.jsonl")).unwrap();
        assert!(
            !trail.lines().any(|line| {
                let row: Value = serde_json::from_str(line).unwrap();
                row["id"] == "one" && row["tries"].as_u64().is_some_and(|tries| tries > 0)
            }),
            "{trail}"
        );
        stop_opencode_fixture_owner(owner);
    }
}

fn start_owner(f: &Fixture) -> FixtureChild {
    FixtureChild(
        Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg("--trusted-owner-profile")
            .arg(&f.profile)
            .env("HOME", &f.root)
            .env_remove("AGENT_HERDER_EXTERNAL_ADAPTERS")
            .env_remove("AGENT_HERDER_WORKFLOW_HOOK_ADDR")
            .env_remove("HERDER_PROCESS_CONFIG")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    )
}

fn assert_finished(owner: &mut std::process::Child, run: &str) {
    let awaited = call_opencode_fixture(
        owner,
        "wait_await",
        json!({
            "target":{"kind":"workflow_run","run_id":run},"timeout_ms":15000
        }),
    );
    assert_eq!(awaited["run_state"], "completed", "{awaited}");
    let status = call_opencode_fixture(owner, "workflow_status", json!({"run_id":run}));
    assert_eq!(status["run"]["result"], "fixture answer", "{status}");
}
