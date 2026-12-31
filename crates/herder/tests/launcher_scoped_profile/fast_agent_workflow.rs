use super::*;
use herder::{application::automation_jobs::JobState, workflows::WorkflowApplication};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// Exercise the real AHAP FastAgent runner, with only the model CLI replaced.
#[test]
#[ignore = "requires the pre-AHAP workflow binary built by the rollback CI recipe"]
fn ahap_workflow_run_survives_rollback() {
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
deadline = time.monotonic() + 120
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

    let current = fs::canonicalize(env!("CARGO_BIN_EXE_herder_native_stdio")).unwrap();
    let previous_source = fs::canonicalize(
        std::env::var_os("HERDER_PRE_AHAP_WORKFLOW_BINARY")
            .expect("run scripts/check-ahap-workflow-rollback.sh"),
    )
    .unwrap();
    assert_ne!(current, previous_source);
    // The launcher rejects executables under a world-writable ancestor such
    // as /tmp, where the CI recipe stages the baseline.
    let previous = f.root.join("herder_native_stdio");
    fs::copy(previous_source, &previous).unwrap();
    let previous = fs::canonicalize(previous).unwrap();

    let source = "export default async function main() { return await ask('fixture work', {model:'fixture-model', questions:false}); }";
    let mut owner = start_owner(&f, &current);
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
    // Force exactly one occurrence due while the owner is offline. The
    // scheduler still chooses the run id and persists its cron receipt.
    state["herder_workflows_v2"]["automations"][0]["next_fire_at_ms"] = json!(1);
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();

    let owner = start_owner(&f, &current);
    let deadline = Instant::now() + Duration::from_secs(30);
    let (schedule, run_id) = loop {
        let state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let schedule = &state["herder_workflows_v2"]["automations"][0];
        if let Some(run_id) = schedule["last_run_id"].as_str() {
            assert_eq!(schedule["workflow"], "only-fast-agent");
            assert_eq!(schedule["last_fired_at_ms"], 1, "{schedule}");
            assert!(
                schedule["next_fire_at_ms"].as_u64().unwrap() > 1,
                "{schedule}"
            );
            break (schedule.clone(), run_id.to_owned());
        }
        assert!(
            Instant::now() < deadline,
            "schedule was not admitted: {state}"
        );
        std::thread::sleep(Duration::from_millis(25));
    };

    let turns = f.root.join("turns");
    let deadline = Instant::now() + Duration::from_secs(30);
    let (call_key, turn_id) = loop {
        let job = WorkflowApplication::read_job(&f.db, &run_id)
            .unwrap()
            .unwrap();
        assert!(!job.state.terminal(), "run ended before rollback: {job:?}");
        if let Some(dispatch) = job.result.as_ref().and_then(|r| r["dispatch"].as_object())
            && let Some((key, receipt)) = dispatch.iter().next()
            && let Some(turn_id) = receipt["turn_id"].as_str()
            && fs::read_to_string(&turns).is_ok_and(|log| log == "sent\n")
        {
            assert_eq!(dispatch.len(), 1);
            assert_eq!(
                WorkflowApplication::job_owner(&job),
                Some("fast-agent-local")
            );
            break (key.clone(), turn_id.to_owned());
        }
        assert!(
            Instant::now() < deadline,
            "no durable turn receipt: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    stop_opencode_fixture_owner(owner);
    let before = WorkflowApplication::read_job(&f.db, &run_id)
        .unwrap()
        .unwrap();
    assert_eq!(fs::read_to_string(&turns).unwrap(), "sent\n");

    // As in the rollout, change both the launcher's and the AHAP runner's
    // executable, not the database, profile identity, or runner home.
    let mut rolled_back = start_owner(&f, &previous);
    let sessions = call_opencode_fixture(
        &mut rolled_back.0,
        "session_list",
        json!({"instance_ref":"fast-agent-local"}),
    );
    assert!(sessions["sessions"].is_array(), "{sessions}");

    // The old owner opened the store and marked the abandoned claim
    // interrupted; with no workflow mount it leaves that run held for upgrade.
    let held = WorkflowApplication::read_job(&f.db, &run_id)
        .unwrap()
        .unwrap();
    assert_eq!(held.state, JobState::Interrupted, "{held:?}");
    assert_eq!(held.id, run_id);
    assert_eq!(held.request_key, before.request_key);
    assert_eq!(held.metadata, before.metadata);
    assert_eq!(held.result, before.result);
    assert_eq!(
        held.result.as_ref().unwrap()["dispatch"][call_key.as_str()]["turn_id"],
        turn_id
    );
    stop_opencode_fixture_owner(rolled_back);

    let state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(state["herder_workflows_v2"]["automations"][0], schedule);
    assert_eq!(fs::read_to_string(&turns).unwrap(), "sent\n");

    let mut owner = start_owner(&f, &current);
    fs::write(f.root.join("release"), "").unwrap();
    assert_finished(&mut owner.0, &run_id);
    let list = call_opencode_fixture(&mut owner.0, "job_list", json!({"limit":20}));
    let jobs = list["jobs"].as_array().unwrap_or_else(|| panic!("{list}"));
    assert_eq!(
        jobs.iter().filter(|job| job["id"] == run_id).count(),
        1,
        "{list}"
    );
    assert_eq!(fs::read_to_string(&turns).unwrap(), "sent\n");
    stop_opencode_fixture_owner(owner);
}

fn start_owner(f: &Fixture, binary: &std::path::Path) -> FixtureChild {
    let mut profile: Value = serde_json::from_slice(&fs::read(&f.profile).unwrap()).unwrap();
    profile["owner"]["executable"] = json!(binary);
    let next = f.profile.with_extension("next");
    fs::write(&next, serde_json::to_vec(&profile).unwrap()).unwrap();
    fs::set_permissions(&next, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(next, &f.profile).unwrap();

    let mut command = Command::new(binary);
    command
        .arg("--trusted-owner-profile")
        .arg(&f.profile)
        .env_clear()
        .env("HOME", &f.root)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if let Some(typescript) = std::env::var_os("AGENT_HERDER_TYPESCRIPT_MODULE") {
        command.env("AGENT_HERDER_TYPESCRIPT_MODULE", typescript);
    }
    FixtureChild(command.spawn().unwrap())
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
