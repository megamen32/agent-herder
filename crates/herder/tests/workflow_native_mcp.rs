//! Real stdio MCP acceptance with a protected owner profile and no AI adapter.
#![cfg(target_os = "linux")]
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

struct Fixture {
    root: tempfile::TempDir,
    profile: PathBuf,
    runtime: PathBuf,
    db: PathBuf,
    work: PathBuf,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AdapterObservation {
    session_bindings: i64,
    adapter_home_entries: usize,
}

fn observe_adapter_state(db: &Path, adapter_home: &Path) -> AdapterObservation {
    let conn = Connection::open(db).unwrap();
    let session_bindings = conn
        .query_row("SELECT count(*) FROM session_bindings", [], |row| {
            row.get(0)
        })
        .unwrap();
    let adapter_home_entries = fs::read_dir(adapter_home)
        .unwrap()
        .try_fold(0, |count, entry| entry.map(|_| count + 1))
        .unwrap();
    AdapterObservation {
        session_bindings,
        adapter_home_entries,
    }
}

impl Fixture {
    fn new() -> Self {
        // Owner profiles require protected ancestors; /tmp's mode1777 is not a
        // valid authority parent even when an individual temporary dir is private.
        let parent = PathBuf::from(std::env::var_os("HOME").unwrap());
        let root = tempfile::Builder::new()
            .prefix("herder-native-mcp-")
            .tempdir_in(parent)
            .unwrap();
        let authority = root.path().join("authority");
        fs::create_dir(&authority).unwrap();
        fs::set_permissions(&authority, fs::Permissions::from_mode(0o700)).unwrap();
        let db = authority.join("state.db");
        let gate = authority.join("gate");
        drop(Writer::create_file(&db).unwrap());
        let conn = Connection::open(&db).unwrap();
        conn.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(1),
        )
        .unwrap();
        conn.execute_batch(include_str!("../src/store/migration_v1_v2.sql"))
            .unwrap();
        conn.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(2),
        )
        .unwrap();
        conn.execute_batch(include_str!("../src/store/migration_v2_v3.sql"))
            .unwrap();
        drop(conn);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&gate)
            .unwrap();
        let meta = file.metadata().unwrap();
        let pin = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
        let mut writer = Writer::open_file(&db).unwrap();
        assert!(
            writer
                .initialize_fresh_stop_authority(&pin, "native-mcp-generation", "test")
                .unwrap()
        );
        writer.migrate_search_v4(&pin).unwrap();
        drop(pin);
        let work = root.path().join("workspace");
        fs::create_dir(&work).unwrap();
        let code_home = root.path().join("empty-adapter-home");
        fs::create_dir(&code_home).unwrap();
        let runtime = authority.join("process-config.json");
        let process = json!({"version":1,"node_ref":"native-mcp-node","worker":env!("CARGO_BIN_EXE_herder_process_worker"),
            "execution_root":root.path().join("processes"),"administrators":["native-mcp-owner"],
            "resources":{"storage_id":"native-mcp-resources","authority_node":"native-mcp-node","root":root.path().join("resources"),"schema":"herder-resource-v1","route":{"type":"local"}}});
        let profile = authority.join("profile.json");
        let data = json!({"database":db,"gate":gate,"generation":"native-mcp-generation","owner":{
            "kind":"fast-agent","principal":"native-mcp-owner","node":"native-mcp-node","instance":"native-mcp-instance",
            "executable":"/usr/bin/false","code_home":code_home,"cwd":work,
            "native_exec":{"enabled":true,"uid":unsafe{libc::geteuid()},"gid":unsafe{libc::getegid()},
                "allowed_cwds":[work],"default_cwd":work,"env":{"PATH":"/usr/bin:/bin","LANG":"C.UTF-8"},
                "isolation":{"kind":"trusted_user"}}
        }});
        for (path, value) in [(&profile, data), (&runtime, process)] {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .unwrap();
            writeln!(f, "{value}").unwrap();
        }
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&work)
                .status()
                .unwrap()
                .success()
        );
        Self {
            root,
            profile,
            runtime,
            db,
            work,
        }
    }
    fn start(&self) -> Mcp {
        self.start_with_process_config(true)
    }
    fn start_with_process_config(&self, installed: bool) -> Mcp {
        let binary = std::env::var_os("HERDER_NATIVE_EXEC_BASELINE_BINARY")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_herder_native_stdio")));
        self.start_binary(&binary, installed)
    }
    fn start_binary(&self, binary: &Path, installed: bool) -> Mcp {
        let mut command = Command::new(binary);
        command.env_clear();
        if installed {
            command.env("HERDER_PROCESS_CONFIG", &self.runtime);
        }
        command
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.root.path())
            .env("TMPDIR", self.root.path())
            .env("HERDER_LEASE_DIR", self.root.path().join("leases"))
            .env(
                "AGENT_HERDER_TYPESCRIPT_MODULE",
                std::env::var_os("AGENT_HERDER_TYPESCRIPT_MODULE").expect("installed TypeScript"),
            )
            .arg("--trusted-owner-profile")
            .arg(&self.profile)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Mcp::spawn(command)
    }
    fn assert_no_sessions(&self) -> AdapterObservation {
        let observed =
            observe_adapter_state(&self.db, &self.root.path().join("empty-adapter-home"));
        assert_eq!(
            observed.session_bindings, 0,
            "native execution cannot create an AI session"
        );
        assert_eq!(
            observed.adapter_home_entries, 0,
            "native execution cannot populate the adapter home"
        );
        observed
    }
}

struct Mcp {
    child: Child,
    input: ChildStdin,
    lines: Receiver<Value>,
    errors: Receiver<String>,
    seq: u64,
}

#[test]
fn native_mcp_observation_reports_actual_database_and_adapter_home_counts() {
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("state.db");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE session_bindings (id TEXT); INSERT INTO session_bindings VALUES ('first'), ('second');",
    ).unwrap();
    drop(conn);
    let adapter_home = root.path().join("adapter-home");
    fs::create_dir(&adapter_home).unwrap();
    fs::write(adapter_home.join("session.json"), "{}").unwrap();
    fs::create_dir(adapter_home.join("cache")).unwrap();
    let observed = observe_adapter_state(&db, &adapter_home);
    assert_eq!(
        serde_json::to_value(observed).unwrap(),
        json!({"sessionBindings":2,"adapterHomeEntries":2}),
        "acceptance receipts must report observations rather than assumed zeros",
    );
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Mcp {
    fn spawn(mut command: Command) -> Self {
        let mut child = command.spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (sender, lines) = mpsc::channel();
        let (err_sender, errors) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str(&line) {
                    let _ = sender.send(value);
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = err_sender.send(line);
            }
        });
        Self {
            child,
            input,
            lines,
            errors,
            seq: 0,
        }
    }
    fn call(&mut self, name: &str, args: Value) -> Value {
        self.seq += 1;
        let request = json!({"jsonrpc":"2.0","id":self.seq,"method":"tools/call","params":{"name":name,"arguments":args,
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"native-exec-acceptance","version":"1"}}}});
        writeln!(self.input, "{request}").unwrap();
        self.input.flush().unwrap();
        loop {
            let reply = self
                .lines
                .recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|_| {
                    panic!(
                        "MCP {name} has no reply; stderr={:?}",
                        self.errors.try_iter().collect::<Vec<_>>()
                    )
                });
            if reply["id"] != self.seq {
                continue;
            }
            assert!(reply.get("error").is_none(), "{reply}");
            assert_ne!(reply["result"]["isError"], true, "{reply}");
            return reply["result"]["structuredContent"].clone();
        }
    }
    fn save(&mut self, name: &str, source: &str) {
        self.call("workflow_save", json!({"name":name,"source":source}));
    }
    fn run(&mut self, name: &str, args: Value) -> String {
        self.call("workflow_run", json!({"name":name,"args":args.to_string()}))["run_id"]
            .as_str()
            .unwrap()
            .into()
    }
    fn status(&mut self, id: &str) -> Value {
        self.call("workflow_status", json!({"run_id":id}))["run"].clone()
    }
    fn until(&mut self, id: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        self.until_for(id, Duration::from_secs(25), predicate)
    }
    fn until_for(
        &mut self,
        id: &str,
        timeout: Duration,
        predicate: impl Fn(&Value) -> bool,
    ) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let status = self.status(id);
            if predicate(&status) {
                return status;
            }
            assert!(
                !matches!(status["state"].as_str(), Some("failed" | "cancelled")),
                "unexpected terminal state {status}"
            );
            assert!(
                Instant::now() < deadline,
                "MCP workflow did not reach expected state: {status}"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

#[test]
fn native_mcp_no_adapter_git_restart_replay_and_tree_cancellation() {
    let f = Fixture::new();
    let mut client = f.start();
    let api = client.call("workflow_get", json!({"name":"example.api"}));
    assert!(
        api["workflow"]["source"]
            .as_str()
            .unwrap()
            .contains("declare function exec")
    );
    client.save("native-marker",r#"export default async function main(args: { work: string }) {
      const git = await exec({argv:["git","status","--short"],cwd:args.work});
      const marker = await step("marker", async s => s.exec({argv:["/bin/sh","-c","printf 'one-marker\\n' >> marker.txt; while [ ! -f restart.release ]; do /bin/sleep 0.02; done; printf finished"],cwd:args.work,timeoutMs:10000}));
      return {git,marker};
    }"#);
    let args = json!({"work":f.work});
    let id = client.run("native-marker", args.clone());
    let running = client.until(&id, |value| {
        value["executions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["state"] == "running"))
            && fs::read_to_string(f.work.join("marker.txt")).is_ok_and(|text| text == "one-marker\n")
    });
    let execution = running["executions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["state"] == "running")
        .unwrap()["executionId"]
        .clone();
    drop(client); // SIGKILL only the dev Herder, leaving its detached worker alive.
    let mut client = f.start();
    client.until(&id, |value| value["executions"].as_array().is_some_and(|rows| rows.iter().any(|row| row["executionId"] == execution && row["state"] == "running")));
    fs::write(f.work.join("restart.release"), "continue").unwrap();
    let complete = client.until(&id, |value| value["state"] == "completed");
    assert_eq!(complete["result"]["git"]["exitCode"], 0);
    assert_eq!(complete["result"]["marker"]["stdout"], "finished");
    assert_eq!(complete["result"]["marker"]["executionId"], execution);
    for _ in 0..3 {
        assert_eq!(client.status(&id)["state"], "completed");
    }
    assert_eq!(client.run("native-marker", args), id);
    assert_eq!(client.call("job_get", json!({"jobId":id}))["job"]["id"],id);
    assert!(client.call("job_list", json!({"limit":20}))["jobs"].as_array().unwrap().iter().any(|job| job["id"] == id));
    assert_eq!(
        fs::read_to_string(f.work.join("marker.txt")).unwrap(),
        "one-marker\n"
    );
    f.assert_no_sessions();

    client.save("native-resume-marker", r#"export default async function main(args: { work: string }) {
      const result = await exec({argv:["/bin/sh","-c","printf 'resume-once\\n' >> resume-marker.txt"],cwd:args.work});
      await artifact("receipt", {executionId:result.executionId,exitCode:result.exitCode}, {title:"Native receipt",kind:"json"});
      throw new Error("synthetic failure after native completion");
    }"#);
    let resume_id = client.run("native-resume-marker", json!({"work":f.work}));
    let failed = client.until(&resume_id, |value| value["state"] == "failed");
    let receipt = client.call("workflow_artifact", json!({"run_id":resume_id,"id":"receipt"}));
    assert_eq!(failed["executions"].as_array().unwrap().len(), 1);
    let original_execution = failed["executions"][0]["executionId"].clone();
    assert!(receipt["artifact"]["content"].as_str().unwrap().contains(original_execution.as_str().unwrap()));
    assert_eq!(client.call("workflow_resume", json!({"run_id":resume_id,"source":"same"}))["run_id"], resume_id);
    let repeated = client.until(&resume_id, |value| value["state"] == "failed");
    assert_eq!(repeated["executions"][0]["executionId"], original_execution);
    assert_eq!(fs::read_to_string(f.work.join("resume-marker.txt")).unwrap(), "resume-once\n");
    f.assert_no_sessions();

    client.save("native-cancel",r#"export default async function main(args: { work: string }) {
       return await exec({argv:["/bin/sh","-c","setsid /bin/sh -c 'echo $$ > detached.pid; exec /bin/sleep 20' & wait"],cwd:args.work,timeoutMs:10000});
    }"#);
    let mut unrelated = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let cancel = client.run("native-cancel", json!({"work":f.work}));
    client.until(&cancel, |value| {
        fs::read_to_string(f.work.join("detached.pid")).is_ok_and(|text| text.trim().parse::<u32>().is_ok()) && value["executions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["state"] == "running"))
    });
    let descendant: u32 = fs::read_to_string(f.work.join("detached.pid")).unwrap().trim().parse().unwrap();
    let descendant = herder::process::capture_process(descendant, "mcp-test").unwrap();
    client.call("workflow_cancel", json!({"run_id":cancel}));
    assert_eq!(client.call("job_cancel", json!({"jobId":cancel}))["job"]["id"],cancel);
    let cancelled = client.until(&cancel, |value| value["state"] == "cancelled");
    assert!(
        cancelled["executions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["state"] == "cancelled")
    );
    assert_eq!(herder::process::observe_process(&descendant), herder::process::ProcessObservation::Gone, "cancelled receipt must match actual descendant termination");
    assert!(unrelated.try_wait().unwrap().is_none());
    unrelated.kill().unwrap();
    unrelated.wait().unwrap();
    f.assert_no_sessions();
    assert!(Path::new(env!("CARGO_BIN_EXE_herder_process_worker")).is_file());
}

/// Run explicitly as the already-built test binary (without a parent Cargo
/// lock), so the real workflow can run the complete project Cargo suite.
#[test]
#[ignore = "explicit real-project MCP acceptance after the normal build gates"]
fn native_mcp_full_git_and_cargo_acceptance() {
    let f = Fixture::new();
    let project = std::env::var_os("HERDER_NATIVE_EXEC_REAL_PROJECT")
        .map(PathBuf::from)
        .expect("explicit isolated project checkout")
        .canonicalize()
        .unwrap();
    let mut profile: Value = serde_json::from_slice(&fs::read(&f.profile).unwrap()).unwrap();
    profile["owner"]["native_exec"]["allowed_cwds"] = json!([f.work, project]);
    // Keep diagnostic output bounded while retaining full-suite failure detail;
    // production/default policy remains the separately tested 64 KiB budget.
    profile["owner"]["native_exec"]["max_output_bytes"] = json!(1_048_576);
    let env = profile["owner"]["native_exec"]["env"]
        .as_object_mut()
        .unwrap();
    for key in [
        "PATH",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_JOBS",
        "RUST_TEST_THREADS",
        "CARGO_PROFILE_DEV_DEBUG",
        "CARGO_PROFILE_TEST_DEBUG",
        "AGENT_HERDER_TYPESCRIPT_MODULE",
    ] {
        if let Ok(value) = std::env::var(key) {
            env.insert(key.into(), json!(value));
        }
    }
    env.insert("HOME".into(), json!(f.root.path()));
    env.insert("TMPDIR".into(), json!(f.root.path()));
    env.insert(
        "HERDER_LEASE_DIR".into(),
        json!(f.root.path().join("leases")),
    );
    fs::write(&f.profile, serde_json::to_vec(&profile).unwrap()).unwrap();
    let mut client = f.start();
    client.save("real-native-project",r#"export default async function main(args: { worktree: string }) {
      const git = await exec({argv:["git","status","--short"],cwd:args.worktree});
      const tests = await exec({argv:["cargo","test","--locked","--no-fail-fast","--manifest-path","crates/herder/Cargo.toml"],cwd:args.worktree,timeoutMs:1800000,maxOutputBytes:1048576});
      return {git,tests};
    }"#);
    let started = Instant::now();
    let id = client.run("real-native-project", json!({"worktree":project}));
    let completed = client.until_for(&id, Duration::from_secs(1800), |run| {
        run["state"] == "completed"
    });
    let elapsed_ms = started.elapsed().as_millis();
    // Validate observed state even when Cargo reports a nonzero program result.
    // No receipt claims zero sessions before these SQLite/filesystem checks.
    let observed = f.assert_no_sessions();
    println!(
        "NATIVE_MCP_PROJECT_RECEIPT {}",
        json!({
            "runId":id,"elapsedMs":elapsed_ms,
            "git":completed["result"]["git"],"tests":completed["result"]["tests"],"executions":completed["executions"],
            "typescriptGuestBudgetElapsedMs":completed["metadata"]["cpu_ms"],
            "sessionBindings":observed.session_bindings,"adapterHomeEntries":observed.adapter_home_entries,
            "fixtureDerived":{"modelCalls":0,"gptadminCalls":0},
            "networkPacketsMeasured":false,
            "measurementNotes":"Session bindings and adapter-home entries are observed in SQLite and the filesystem before publishing this receipt or checking command exit codes. The guest budget counter records wall elapsed guest replay time, not OS CPU time. Model/GPTAdmin counts follow from the fixture's absent AI adapter and GPTAdmin relay; they describe Herder workflow-host integrations, not call telemetry or packet capture."
        })
    );
    assert_eq!(completed["result"]["git"]["exitCode"], 0);
    assert_eq!(completed["result"]["tests"]["exitCode"], 0, "{completed}");
}

fn process_metrics(pid: u32) -> (f64, u64) {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    let ticks = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    assert!(hz > 0);
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let peak_kib = status
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmHWM:")?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
        .unwrap();
    (ticks as f64 / hz as f64, peak_kib)
}

/// A reproducible native-only measurement. No AI or external MCP baseline is
/// manufactured by spending model quota. Each sample has its own durable key.
#[test]
#[ignore = "explicit native benchmark after the functional acceptance gates"]
fn native_mcp_measure_trivial_command() {
    let f = Fixture::new();
    let mut client = f.start();
    client.save(
        "native-measure",
        r#"export default async function main(args: { sample: number }) {
      void args.sample;
      return await exec({argv:["/usr/bin/true"]});
    }"#,
    );
    let store =
        herder::process::ExecutionStore::open(f.root.path().join("processes"), "native-mcp-node")
            .unwrap();
    let mut samples = Vec::new();
    for sample in 0..5 {
        let (cpu_before, _) = process_metrics(client.child.id());
        let requests_before = client.seq;
        let start = Instant::now();
        let id = client.run("native-measure", json!({"sample":sample}));
        let complete = client.until(&id, |value| value["state"] == "completed");
        let wall_ms = start.elapsed().as_millis();
        let (cpu_after, peak_kib) = process_metrics(client.child.id());
        assert_eq!(complete["result"]["exitCode"], 0);
        let execution = complete["result"]["executionId"].as_str().unwrap();
        let snapshot = store.status(execution).unwrap();
        samples.push(json!({
            "sample":sample,
            "runId":id,
            "executionId":execution,
            "admissionToSpawnMs":snapshot.record.started_at_unix_ms.unwrap().saturating_sub(complete["created_at_ms"].as_u64().unwrap()),
            "observedWorkflowWallMs":wall_ms,
            "processDurationMs":complete["result"]["durationMs"],
            "typescriptGuestBudgetElapsedMs":complete["metadata"]["cpu_ms"],
            "herderCpuSec":cpu_after-cpu_before,
            "herderPeakRssKiB":peak_kib,
            "metadataJournalJsonBytes":serde_json::to_vec(&complete["metadata"]["journal"]).unwrap().len(),
            "stdioMcpRequests":client.seq-requests_before
        }));
    }
    let observed = f.assert_no_sessions();
    println!(
        "NATIVE_MCP_BENCHMARK {}",
        json!({
            "samples":samples,"sessionBindings":observed.session_bindings,"adapterHomeEntries":observed.adapter_home_entries,
            "fixtureDerived":{"modelCalls":0,"modelTokens":0,"gptadminCalls":0,"externalServiceRequests":0},
            "networkPacketsMeasured":false,
            "measurementNotes":"Command is /usr/bin/true. The guest budget counter records wall elapsed guest replay time, not OS CPU time. metadataJournalJsonBytes measures only serialized metadata.journal, excluding remaining job state/results and process-store inputs, records, receipts and logs. Herder CPU excludes detached workers and compiler children; Herder RSS is its lifetime high-water mark, not total tree memory. Workflow wall includes 500ms status polling and the existing scheduler. Fixture-derived model/service counts describe unavailable Herder host integrations, not measured calls or packets."
        })
    );
}

#[test]
fn native_mcp_bash_defaults_to_service_user_without_exec_configuration() {
    let f = Fixture::new();
    let mut profile: Value = serde_json::from_slice(&fs::read(&f.profile).unwrap()).unwrap();
    profile["owner"].as_object_mut().unwrap().remove("native_exec");
    fs::write(&f.profile, serde_json::to_vec(&profile).unwrap()).unwrap();
    // Mirror the deployed artifact: immutable binary below a release
    // catalog writable by a deployment group. The owner profile is separate.
    let releases = f.root.path().join("group-writable-releases");
    fs::create_dir(&releases).unwrap();
    fs::set_permissions(&releases, fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(fs::metadata(&releases).unwrap().mode() & 0o777, 0o775);
    let release = releases.join("sha");
    fs::create_dir(&release).unwrap();
    fs::set_permissions(&release, fs::Permissions::from_mode(0o700)).unwrap();
    let binary = release.join("herder_native_stdio");
    let source = std::env::var_os("HERDER_NATIVE_EXEC_BASELINE_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_herder_native_stdio")));
    fs::copy(source, &binary).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o500)).unwrap();
    let mut client = f.start_binary(&binary, false);
    client.save("service-bash", r#"export default async function main() {
        return await exec({argv:["/bin/bash","-c","id -u; id -g; id -G; pwd"], timeoutMs:5000});
    }"#);
    // A deployment may remove the catalog entry after startup. Only the
    // currently mapped image can run the exact worker in that case.
    fs::remove_file(&binary).unwrap();
    let id = client.run("service-bash", json!({}));
    let done = client.until(&id, |value| value["state"] == "completed");
    assert_eq!(done["result"]["exitCode"], 0);
    let [uid, gid, groups, cwd] = done["result"]["stdout"].as_str().unwrap()
        .lines().collect::<Vec<_>>().try_into().unwrap();
    assert_eq!(uid.parse::<u32>().unwrap(), unsafe { libc::geteuid() });
    assert_eq!(gid.parse::<u32>().unwrap(), unsafe { libc::getegid() });
    let process_groups = Command::new("/usr/bin/id").arg("-G").output().unwrap();
    assert_eq!(groups, std::str::from_utf8(&process_groups.stdout).unwrap().trim());
    assert_eq!(Path::new(cwd), f.work);
    f.assert_no_sessions();
}
