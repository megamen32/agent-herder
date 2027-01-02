use super::*;
use herder::workflows::WorkflowApplication;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// Exercise the real hand-out through the trusted local FastAgent adapter,
/// with a fake CLI and a private fixture root. A replacement must retain the
/// original admitted turn, not adopt an unrelated session or repeat the item.
#[test]
fn trusted_owner_other_ahap_types_fast_agent_hand_out_keeps_the_admitted_turn_across_worker_cut() {
    for case in ["lease", "marker", "worktree", "missing", "missing-expired"] {
        let f = Fixture::new();
        f.migrate_v4();
        let workspace = f.root.join("workspace");
        fs::create_dir(&workspace).unwrap();
        fs::write(f.root.join("case"), case).unwrap();
        let cli = f.root.join("fast-agent");
        fs::write(
            &cli,
            r#"#!/usr/bin/python3
import datetime, hashlib, json, os, pathlib, signal, socket, sys, time
args = sys.argv
def arg(key): return args[args.index(key)+1]
home = pathlib.Path(arg('--home'))
work = pathlib.Path(arg('--workspace'))
assert work == pathlib.Path.cwd() == home / 'workspace'
assert arg('--model') == 'fixture-model'
case = (home/'case').read_text()
prompt = pathlib.Path(arg('--prompt-file'))
raw = json.loads(prompt.read_text())['messages'][0]['content']['text']
row_path = prompt.parent/'session'
def row(): return json.loads(row_path.read_text())
def wait_for(ready):
    deadline = time.monotonic() + 30
    while home.is_dir() and time.monotonic() < deadline:
        if ready(): return
        time.sleep(.02)
    sys.exit('fixture did not reach its barrier')
def snapshot(sid, text):
    d = home/'sessions'/sid
    d.mkdir(parents=True, exist_ok=True)
    (d/'session.json').write_text(json.dumps({'session_id':sid,
        'continuation':{'cwd':str(work)},'metadata':{'last_user_prompt':text}}))
def log(text):
    with (home/'turns').open('a') as f: print(text, file=f)
sid = 'native-original'
if not (home/'started').exists():
    assert '--resume' not in args
    wait_for(lambda: (row().get('process') or {}).get('pid') == os.getpid())
    turn = row()['turn']
    assert raw.startswith('<!-- herder-fast-agent-turn:' + turn + ' -->')
    (home/'original-turn').write_text(turn)
    (work/'saved-work').write_text('first generation')
    snapshot('unrelated', '<!-- herder-fast-agent-turn:foreign -->\nother work')
    log('original')
    if case == 'lease':
        snapshot(sid, 'no persisted prompt yet')
        locks = home/'sessions'/'.locks'
        locks.mkdir()
        key = sid+'-'+hashlib.sha256(sid.encode()).hexdigest()[:12]+'.owner.json'
        (locks/key).write_text(json.dumps({'pid':os.getpid(),'host':socket.gethostname(),
            'surface':'harness','started_at':datetime.datetime.now(datetime.timezone.utc).isoformat()}))
        wait_for(lambda: row().get('nativeId') == sid)
    else:
        assert row().get('nativeId') is None
    parent = os.getppid()
    (home/'started').touch()
    wait_for(lambda: (home/'cut').exists())
    assert parent > 1 and parent == os.getppid()
    os.kill(parent, signal.SIGKILL)
    if case == 'marker':
        # The checkpoint arrives after the original supervisor is gone.
        snapshot(sid, raw)
    (home/'cutting').touch()
    os.kill(os.getpid(), signal.SIGKILL)
assert not case.startswith('missing')
assert row()['turn'] == (home/'original-turn').read_text()
assert (work/'saved-work').read_text() == 'first generation'
assert 'Your turn was cut off' in raw and 'fixture original brief' in raw
if case in ('lease','marker'):
    assert arg('--resume') == sid
else:
    assert '--resume' not in args
    sid = 'native-from-worktree'
snapshot(sid, raw)
pathlib.Path(arg('--trajectory-output')).write_text(json.dumps({'session_id':sid}))
log(sid)
print(json.dumps({'outcome':'done','result':'resumed fixture work',
    'checked':'no_code'}))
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
        let channels = f.root.join("channels");
        fs::create_dir(&channels).unwrap();
        fs::write(channels.join("worker-models.json"), json!({
            "sizes":{"S":["Fixture"]},"places":{"Fixture":{"instance":"fast-agent-local","model":"fixture-model"}}
        }).to_string()).unwrap();

        let mut owner = start_owner(&f);
        let filed = call_opencode_fixture(
            &mut owner.0,
            "goal_set",
            json!({
                "me":"lead","topic":"plan","cwd":workspace,"id":"one","text":"fixture original brief","size":"S","state":"open"
            }),
        );
        assert_eq!(filed["task"]["state"], "open", "{filed}");
        let saved = call_opencode_fixture(
            &mut owner.0,
            "workflow_save",
            json!({
                "name":"hand-out","source":include_str!("../../workflows/hand-out.ts"),"triggers":[]
            }),
        );
        assert_eq!(saved["workflow"]["name"], "hand-out", "{saved}");
        let run = call_opencode_fixture(
            &mut owner.0,
            "workflow_run",
            json!({"name":"hand-out","args":"{}"}),
        );
        let id = run["run_id"].as_str().unwrap_or_else(|| panic!("{run}"));

        // The workflow must have a durable receipt for the exact turn that
        // is actually blocked inside the fake CLI before the restart.
        let deadline = Instant::now() + Duration::from_secs(20);
        let original_turn = loop {
            let job = WorkflowApplication::read_job(&f.db, id).unwrap().unwrap();
            let receipt = job
                .result
                .as_ref()
                .and_then(|r| r["dispatch"].as_object())
                .and_then(|calls| calls.values().find_map(|call| call["turn_id"].as_str()));
            if let Some(receipt) = receipt
                && f.root.join("started").exists()
            {
                let turn = fs::read_to_string(f.root.join("original-turn")).unwrap();
                let body: Value =
                    serde_json::from_str(receipt.strip_prefix("ahap-receipt:v1:").unwrap())
                        .unwrap();
                assert_eq!(body["kind"], "message");
                assert_eq!(body["native_id"], turn, "{case}");
                break turn;
            }
            assert!(
                Instant::now() < deadline,
                "{case}: worker was not admitted: {job:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        };
        stop_opencode_fixture_owner(owner);
        if case.starts_with("missing") {
            fs::rename(&workspace, f.root.join("moved-workspace")).unwrap();
        }
        if case == "missing-expired" {
            // Simulate elapsed downtime at the persisted dispatch boundary.
            // A stop retry is already deferred; the first poll must report
            // what happened to the admitted turn, not issue a new stop.
            WorkflowApplication::open_jobs(&f.db)
                .unwrap()
                .update(id, |job| {
                    let calls = job.result.as_mut().unwrap()["dispatch"]
                        .as_object_mut()
                        .unwrap();
                    let dispatch = calls
                        .values_mut()
                        .find(|call| call["turn_id"].is_string())
                        .unwrap();
                    dispatch["started_at"] = json!(0);
                    dispatch["stop_retry_at"] = json!(u64::MAX);
                })
                .unwrap()
                .expect("admitted hand-out still exists");
        }
        // The fake CLI only cuts its own verified parent and itself.
        fs::write(f.root.join("cut"), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !f.root.join("cutting").exists() {
            assert!(Instant::now() < deadline, "{case}: fake worker did not cut");
            std::thread::sleep(Duration::from_millis(25));
        }
        let mut owner = start_owner(&f);
        let awaited = call_opencode_fixture(
            &mut owner.0,
            "wait_await",
            json!({
                "target":{"kind":"workflow_run","run_id":id},"timeout_ms":30000
            }),
        );
        assert_eq!(awaited["run_state"], "completed", "{case}: {awaited}");
        let list = call_opencode_fixture(
            &mut owner.0,
            "goal_list",
            json!({"topic":"plan","all":true}),
        );
        let task = &list["tasks"][0];
        let calls = fs::read_to_string(f.root.join("turns")).unwrap();
        assert_eq!(
            fs::read_to_string(f.root.join("original-turn")).unwrap(),
            original_turn
        );
        let trail = fs::read_to_string(channels.join("topics/plan.jsonl")).unwrap();
        assert!(
            !trail.lines().any(|line| {
                let row: Value = serde_json::from_str(line).unwrap();
                row["id"] == "one" && row["tries"].as_u64().is_some_and(|tries| tries > 0)
            }),
            "{case}: {trail}"
        );
        if case.starts_with("missing") {
            assert_eq!(task["standing"], "free", "{task}");
            assert!(
                task["note"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("Released after a Herder restart"),
                "{task}"
            );
            assert!(task["due"].as_str().is_none_or(str::is_empty), "{task}");
            assert_eq!(calls, "original\n");
        } else {
            assert_eq!(task["state"], "done", "{case}: {task}");
            assert!(
                task["note"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("resumed fixture work"),
                "{task}"
            );
            let expected = if case == "worktree" {
                "native-from-worktree"
            } else {
                "native-original"
            };
            assert_eq!(calls, format!("original\n{expected}\n"));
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
