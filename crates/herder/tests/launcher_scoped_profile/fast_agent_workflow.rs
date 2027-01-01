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

/// Cut both worker processes, not just the owner connection, as a rollout can.
#[cfg(target_os = "linux")]
#[test]
fn trusted_owner_other_ahap_types_fast_agent_hand_out_survives_a_cut_first_turn() {
    for case in ["native", "worktree", "missing"] {
        let f = Fixture::new();
        f.migrate_v4();
        let workspace = f.root.join("workspace");
        fs::create_dir(&workspace).unwrap();
        fs::write(f.root.join("case"), case).unwrap();
        let cli = f.root.join("fast-agent");
        fs::write(&cli, r#"#!/usr/bin/python3
import json, os, pathlib, sys, time
args = sys.argv
def arg(key): return args[args.index(key) + 1]
home = pathlib.Path(arg('--home'))
work = pathlib.Path(arg('--workspace'))
assert work == pathlib.Path.cwd() == home / 'workspace'
case = (home / 'case').read_text()
started = home / 'started'
sid = 'native-first'
def snapshot(id):
    session = home / 'sessions' / id
    session.mkdir(parents=True, exist_ok=True)
    (session/'session.json').write_text(json.dumps({'session_id': id}))
if not started.exists():
    assert '--resume' not in args
    (work / 'saved-work').write_text('first generation')
    if case == 'native':
        snapshot(sid)
        if '--atif2-output' in args:
            journal = arg('--atif2-output').removesuffix('.atif.jsonl') + '.atif-e.jsonl'
            pathlib.Path(journal).write_text(json.dumps({'type':'event','session_id':sid,
                'event':{'session':{'extensions':{'ai.fast-agent':{'producer':{'name':'fast-agent'}}}}}}) + '\n')
    else:
        snapshot('unrelated')
    session_row = pathlib.Path(arg('--prompt-file')).parent / 'session'
    deadline = time.monotonic() + 10
    while (json.loads(session_row.read_text()).get('process') or {}).get('pid') != os.getpid():
        if time.monotonic() >= deadline: sys.exit('missing Herder process receipt')
        time.sleep(.02)
    tmp = started.with_suffix('.tmp')
    tmp.write_text(f'{os.getppid()} {os.getpid()}')
    tmp.rename(started)
    deadline = time.monotonic() + 30
    while home.is_dir() and time.monotonic() < deadline:
        time.sleep(.02)
    sys.exit('fixture was not cut')
assert (work / 'saved-work').read_text() == 'first generation'
assert case != 'missing'
text = json.loads(pathlib.Path(arg('--prompt-file')).read_text())['messages'][0]['content']['text']
assert 'cut off by a Herder restart' in text
if case == 'native':
    assert arg('--resume') == sid
else:
    assert '--resume' not in args and 'fixture original brief' in text
    sid = 'native-from-worktree'
snapshot(sid)
pathlib.Path(arg('--trajectory-output')).write_text(json.dumps({'session_id':sid}))
(home/'resumed').write_text(sid)
print(json.dumps({'outcome':'done','result':'resumed fixture work','checked':'no_code',
                  'pr':'https://github.com/example/example/pull/1'}))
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
        fs::create_dir(f.root.join("channels")).unwrap();
        fs::write(f.root.join("channels/worker-models.json"), json!({
            "sizes":{"S":["Fixture"]},"places":{"Fixture":{"instance":"fast-agent-local","model":"fixture-model"}}
        }).to_string()).unwrap();

        let mut owner = start_owner(&f);
        let source = include_str!("../../workflows/hand-out.ts");
        let filed = call_opencode_fixture(&mut owner.0, "goal_set", json!({
            "me":"lead","topic":"plan","cwd":workspace,"id":"one","text":"fixture original brief","size":"S","state":"open"
        }));
        assert_eq!(filed["task"]["state"], "open", "{filed}");
        call_opencode_fixture(&mut owner.0, "workflow_save", json!({"name":"hand-out","source":source,"triggers":[]}));
        let run = call_opencode_fixture(&mut owner.0, "workflow_run", json!({"name":"hand-out","args":"{}"}));
        let id = run["run_id"].as_str().unwrap_or_else(|| panic!("{run}"));

        // The fake CLI is blocked after checkpointing, and the original send's
        // receipt is durable. Kill the exact helper and CLI for this fixture.
        let deadline = Instant::now() + Duration::from_secs(15);
        let pids = loop {
            let job = WorkflowApplication::read_job(&f.db, id).unwrap().unwrap();
            let admitted = job.result.as_ref().and_then(|r| r["dispatch"].as_object())
                .is_some_and(|calls| calls.values().any(|call| call["turn_id"].is_string()));
            if admitted && let Ok(pids) = fs::read_to_string(f.root.join("started")) {
                break pids;
            }
            assert!(Instant::now() < deadline, "{case}: worker was not admitted: {job:?}");
            std::thread::sleep(Duration::from_millis(25));
        };
        stop_opencode_fixture_owner(owner);
        for pid in pids.split_whitespace() {
            let pid: libc::pid_t = pid.parse().unwrap();
            assert!(pid > 1);
            assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        }
        if case == "missing" {
            fs::rename(&workspace, f.root.join("moved-workspace")).unwrap();
        }
        let mut owner = start_owner(&f);
        let awaited = call_opencode_fixture(&mut owner.0, "wait_await", json!({
            "target":{"kind":"workflow_run","run_id":id},"timeout_ms":25000
        }));
        assert_eq!(awaited["run_state"], "completed", "{case}: {awaited}");
        let list = call_opencode_fixture(&mut owner.0, "goal_list", json!({"topic":"plan","all":true}));
        let task = &list["tasks"][0];
        let log = fs::read_to_string(f.root.join("channels/topics/plan.jsonl")).unwrap();
        assert!(!log.contains("without a result"), "{case}: {log}");
        if case == "missing" {
            assert_eq!(task["standing"], "free", "{task}");
            assert!(task["note"].as_str().unwrap_or_default().contains("without using a try"), "{task}");
            assert!(task["due"].as_str().is_none_or(str::is_empty), "{task}");
            assert!(!f.root.join("resumed").exists());
        } else {
            assert_eq!(task["state"], "done", "{case}: {task}");
            assert_eq!(fs::read_to_string(f.root.join("resumed")).unwrap(),
                if case == "native" { "native-first" } else { "native-from-worktree" });
        }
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
