//! A real herder-http process takes runner changes from its owner list file without a restart:
//! a swap keeps the herder process and the other runners, a send in flight finishes on the old
//! runner, a new instance comes up, a failing runner keeps the old one, and a broken runner at
//! start is brought up by a fix and a touch of the list.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use axum::{Router, http::StatusCode};
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/refresh_adapter.py");

struct Herder {
    child: Child,
    base: String,
}

impl Drop for Herder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Seeds the authority that every owner profile of the test shares.
fn seed(root: &Path) -> (PathBuf, PathBuf) {
    let db = root.join("state.db");
    let gate = root.join("gate");
    drop(Writer::create_file(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    for (version, sql) in [
        (1, include_str!("../../herder/src/store/migration_v1_v2.sql")),
        (2, include_str!("../../herder/src/store/migration_v2_v3.sql")),
    ] {
        conn.create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8, move |_| Ok(version))
            .unwrap();
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);
    let file = OpenOptions::new().create_new(true).write(true).mode(0o600).open(&gate).unwrap();
    let meta = file.metadata().unwrap();
    let pin = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
    let mut writer = Writer::open_file(&db).unwrap();
    writer.initialize_fresh_stop_authority(&pin, "generation", "fixture").unwrap();
    writer.migrate_search_v4(&pin).unwrap();
    drop(pin);
    (db, gate)
}

fn private(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// A runner version: a wrapper executable that runs the version's script with python.
fn runner(root: &Path, version: &str, script_text: Option<&str>) -> (PathBuf, PathBuf) {
    let script = root.join(format!("runner-{version}.py"));
    match script_text {
        Some(text) => private(&script, text),
        None => fs::copy(FIXTURE, &script).map(|_| ()).unwrap(),
    }
    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
    let wrapper = root.join(format!("wrapper-{version}.sh"));
    fs::write(&wrapper, "#!/bin/sh\nexec /usr/bin/python3 \"$@\"\n").unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    (wrapper, script)
}

/// One owner profile. The runner decides the executable and the script; nothing else changes
/// between versions, so the fingerprint stays the same.
fn profile(root: &Path, db: &Path, gate: &Path, tag: &str, instance: &str, node: &str, runner: &(PathBuf, PathBuf)) -> PathBuf {
    let path = root.join(format!("profile-{tag}.json"));
    let cfg = json!({
        "database": db, "gate": gate, "generation": "generation",
        "owner": {
            "kind": "chatgpt", "principal": "owner", "node": node, "instance": instance,
            "code_home": root, "cwd": root,
            "executable": runner.0, "ahap_script": runner.1,
            "ahap_env": {"AHAP_BROWSER_PAGE_ID": instance}
        }
    });
    private(&path, &cfg.to_string());
    path
}

fn write_list(root: &Path, profiles: &[&PathBuf]) -> PathBuf {
    let list = root.join("owners.json");
    let body = json!({"version": 1, "profiles": profiles});
    private(&list, &body.to_string());
    list
}

fn spawn(root: &Path, profiles: &[&PathBuf], list: &Path, sso: &str) -> Herder {
    spawn_with(root, profiles, list, sso, &[])
}

fn spawn_with(root: &Path, profiles: &[&PathBuf], list: &Path, sso: &str, extra: &[&str]) -> Herder {
    let log = fs::File::create(root.join("herder.log")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_herder-http"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", root)
        .env("HOME", root)
        .env("AGENT_HERDER_SSO_CHECK_URL", sso)
        .env("AGENT_HERDER_SSO_OWNER", "owner")
        .args(["--listen", "127.0.0.1:0"]);
    for profile in profiles {
        command.arg("--trusted-owner-profile").arg(profile);
    }
    command.arg("--owner-profile-list").arg(list).args(extra);
    let child = command.stdout(Stdio::null()).stderr(log).spawn().unwrap();
    let mut herder = Herder { child, base: String::new() };
    let started = Instant::now();
    loop {
        let text = fs::read_to_string(root.join("herder.log")).unwrap_or_default();
        if let Some(address) = text.lines().find_map(|line| line.strip_prefix("herder-http: listening on ")) {
            herder.base = format!("http://{address}");
            return herder;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "herder did not listen:\n{text}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Polls `check` until it returns a value, or fails with the last state after the timeout.
fn wait_for<T>(root: &Path, what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(value) = check() {
            return value;
        }
        if started.elapsed() >= Duration::from_secs(60) {
            let status = fs::read_to_string(root.join("owners.json.status.json")).unwrap_or_default();
            let log = fs::read_to_string(root.join("herder.log")).unwrap_or_default();
            let tail: Vec<&str> = log.lines().rev().take(25).collect();
            panic!("timed out waiting for {what}\nstatus: {status}\nlog tail:\n{}", tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The status row of one instance, when the status file has it.
fn row(root: &Path, instance: &str) -> Option<Value> {
    let text = fs::read_to_string(root.join("owners.json.status.json")).ok()?;
    let status: Value = serde_json::from_str(&text).ok()?;
    status["instances"].as_array()?.iter().find(|r| r["instance"] == instance).cloned()
}

fn is_current(root: &Path, instance: &str, executable: &Path) -> bool {
    row(root, instance).is_some_and(|r| {
        r["state"] == "current" && r["executable"] == executable.display().to_string()
    })
}

fn pid_of(root: &Path, instance: &str) -> Option<u32> {
    fs::read_to_string(root.join("pids").join(instance)).ok()?.trim().parse().ok()
}

/// One MCP tool call, as a 2025 client sends it.
async fn tool(base: &str, name: &str, arguments: Value) -> Value {
    call(reqwest::Client::new().post(format!("{base}/mcp")), name, arguments).await
}

async fn call(request: reqwest::RequestBuilder, name: &str, arguments: Value) -> Value {
    let answer = request
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":arguments,"_meta":{}}}))
        .send()
        .await
        .unwrap();
    let status = answer.status();
    let body = answer.text().await.unwrap();
    assert_eq!(status, 200, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    body["result"]["structuredContent"].clone()
}

async fn caller(base: &str, me: &str) -> Value {
    let request = reqwest::Client::new()
        .post(format!("{base}/mcp"))
        .header("x-opencode-session", "ses_Late");
    let read = call(request, "mailbox_read", json!({"topic":"wake", "me":me})).await;
    assert!(read["wake"].is_object(), "{read}");
    read["wake"]["session"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn caller_follows_the_owner_list_without_restart() {
    let dir = tempfile::Builder::new().prefix("caller-")
        .tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (db, gate) = seed(&root);
    let first = profile(&root, &db, &gate, "a", "a", "local", &runner(&root, "a", None));
    let script = include_str!("fixtures/refresh_adapter.py")
        .replace("chatgpt", "opencode")
        .replace("os.environ[\"AHAP_BROWSER_PAGE_ID\"]", "'late'");
    let late = runner(&root, "late", Some(&script));
    let path = root.join("late.json");
    private(&path, &json!({
        "database": db, "gate": gate, "generation": "generation",
        "owner": {"kind":"opencode", "principal":"owner", "node":"local", "instance":"late",
            "code_home":root, "cwd":root, "executable":late.0, "ahap_script":late.1,
            "ahap_base_url":"http://127.0.0.1:1"}
    }).to_string());
    let list = write_list(&root, &[&first]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sso = format!("http://{}/check", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let check = || async { (StatusCode::NO_CONTENT, [("X-GPTAdmin-User", "owner")]) };
        axum::serve(listener, Router::new().fallback(check)).await.unwrap();
    });
    let herder = spawn(&root, &[&first], &list, &sso);
    tool(&herder.base, "mailbox_post", json!({"topic":"wake","me":"seed","text":"hello"})).await;
    assert_eq!(caller(&herder.base, "before").await, Value::Null);
    write_list(&root, &[&first, &path]);
    wait_for(&root, "late current", || is_current(&root, "late", &late.0).then_some(()));
    assert_eq!(caller(&herder.base, "during").await, "opencode:ses_Late");
    write_list(&root, &[&first]);
    wait_for(&root, "late removed", || row(&root, "late").filter(|r| r["state"] == "needs_restart"));
    assert_eq!(caller(&herder.base, "after").await, Value::Null);
}

/// The runner executable each instance reports through discover_instances.
async fn runners(base: &str) -> Vec<(String, String)> {
    let found = tool(base, "discover_instances", json!({})).await;
    found["instances"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    (
                        row["instance_ref"].as_str().unwrap_or_default().to_owned(),
                        row["runner"]["executable"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A message to a session, as the deliver tool sends it.
async fn send(base: &str, session_ref: &str, key: &str, message: &str) -> Value {
    tool(base, "deliver_message", json!({"session_ref": session_ref, "message": message, "mode": "queue", "request_key": key})).await
}

fn trace_lines(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("trace.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_executable_does_not_stop_other_owners() {
    let dir = tempfile::Builder::new()
        .prefix("refused-executable-")
        // The pinned gate requires a private parent even with CI's default umask.
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (db, gate) = seed(&root);
    let good = runner(&root, "good", None);
    let link = root.join("refused.sh");
    std::os::unix::fs::symlink(&good.0, &link).unwrap();
    let bad = profile(&root, &db, &gate, "bad", "bad", "local", &(link, good.1.clone()));
    let healthy = profile(&root, &db, &gate, "good", "good", "local", &good);
    fs::create_dir(root.join("pids")).unwrap();
    let list = write_list(&root, &[&bad, &healthy]);
    let herder = spawn(&root, &[&bad, &healthy], &list, "http://127.0.0.1:1");
    wait_for(&root, "good current", || is_current(&root, "good", &good.0).then_some(()));
    let refused = wait_for(&root, "bad failed", || row(&root, "bad").filter(|r| r["state"] == "failed"));
    assert_eq!(refused["reason"], "adapter_executable_untrusted");
    assert!(runners(&herder.base).await.contains(&("good".into(), good.0.display().to_string())));
    assert!(pid_of(&root, "bad").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runners_change_without_a_restart() {
    let dir = tempfile::Builder::new()
        .prefix("adapter-refresh-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (db, gate) = seed(&root);
    let v1 = runner(&root, "v1", None);
    let v2 = runner(&root, "v2", None);
    let v2b = runner(&root, "v2b", None);
    let v3 = runner(&root, "v3", Some("import sys\nsys.exit(3)\n"));
    let broken = runner(&root, "broken", Some("import sys\nsys.exit(4)\n"));
    let a1 = profile(&root, &db, &gate, "a1", "a", "node-a", &v1);
    let a2 = profile(&root, &db, &gate, "a2", "a", "node-a", &v2);
    let a2b = profile(&root, &db, &gate, "a2b", "a", "node-a", &v2b);
    let a3 = profile(&root, &db, &gate, "a3", "a", "node-a", &v3);
    let b = profile(&root, &db, &gate, "b", "b", "node-b", &v1);
    let c = profile(&root, &db, &gate, "c", "c", "node-c", &v1);
    let d = profile(&root, &db, &gate, "d", "d", "node-d", &broken);
    fs::create_dir_all(root.join("pids")).unwrap();
    let list = write_list(&root, &[&a1, &b, &d]);
    let sso_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sso = format!("http://{}/check", sso_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(sso_listener, Router::new().fallback(|| async { (StatusCode::NO_CONTENT, [("X-GPTAdmin-User", "owner")]) })).await;
    });

    let mut herder = spawn(&root, &[&a1, &b, &d], &list, &sso);
    let base = herder.base.clone();
    // Start: a and b run; d is down because its runner exits at once. The status shows it.
    wait_for(&root, "the first status", || row(&root, "d").filter(|r| r["state"] == "failed"));
    assert!(is_current(&root, "a", &v1.0), "{:?}", row(&root, "a"));
    let b_pid = wait_for(&root, "b's runner", || pid_of(&root, "b"));
    let d_row = row(&root, "d").unwrap();
    assert!(d_row["reason"].as_str().is_some_and(|r| !r.is_empty()), "{d_row}");

    // The owner refuses sends to a session it does not know: create one on a first.
    let made = tool(&base, "session_create", json!({"instance_ref":"a","prompt":"start a","request_key":"create-a-0"})).await;
    let session_a = made["create"]["session_ref"].as_str().expect("session of a").to_owned();

    // 1. The list points a at runner v2: a answers v2, herder and b keep their processes.
    let herder_pid = herder.child.id();
    let a_before = pid_of(&root, "a");
    write_list(&root, &[&a2, &b, &d]);
    wait_for(&root, "a on v2", || is_current(&root, "a", &v2.0).then_some(()));
    assert_eq!(herder.child.id(), herder_pid);
    assert!(herder.child.try_wait().unwrap().is_none(), "herder exited");
    assert_eq!(pid_of(&root, "b"), Some(b_pid), "b's runner was restarted");
    assert_ne!(pid_of(&root, "a"), a_before, "a's runner did not change");
    let seen = runners(&base).await;
    assert!(seen.contains(&("a".into(), v2.0.display().to_string())), "{seen:?}");

    // 2. A send in flight on a finishes on the old runner while the swap waits for it.
    let inflight = tokio::spawn({
        let (base, session_a) = (base.clone(), session_a.clone());
        async move { send(&base, &session_a, "slow-1", "slow one").await }
    });
    tokio::time::sleep(Duration::from_millis(800)).await;
    write_list(&root, &[&a2b, &b, &d]);
    let answer = inflight.await.unwrap();
    assert!(answer.to_string().contains("confirmed"), "the send in flight did not confirm: {answer}");
    wait_for(&root, "a on v2b", || is_current(&root, "a", &v2b.0).then_some(()));
    let sends: Vec<_> = trace_lines(&root).into_iter().filter(|l| l.ends_with(" send slow one")).collect();
    assert_eq!(sends, vec!["v2 a send slow one".to_owned()], "the send ran more than once");

    // 3. A new instance c comes up: discover lists it, the panel lists its sessions, and a
    //    session can be created on it.
    write_list(&root, &[&a2b, &b, &c, &d]);
    wait_for(&root, "c current", || is_current(&root, "c", &v1.0).then_some(()));
    let seen = runners(&base).await;
    assert!(seen.contains(&("c".into(), v1.0.display().to_string())), "{seen:?}");
    let created = tool(&base, "session_create", json!({"instance_ref":"c","prompt":"hello from create","request_key":"create-c-1"})).await;
    assert!(created.is_object(), "{created}");
    let panel = reqwest::Client::new()
        .get(format!("{base}/api/sessions"))
        .header(reqwest::header::COOKIE, "owner=test")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(panel.to_string().contains("node-c"), "panel lists no session of c: {panel}");

    // 4. A runner that exits at once: a keeps v2b and says why it failed.
    write_list(&root, &[&a3, &b, &c, &d]);
    wait_for(&root, "a failed", || row(&root, "a").filter(|r| r["state"] == "failed"));
    let failed = row(&root, "a").unwrap();
    assert!(failed["reason"].as_str().is_some_and(|r| !r.is_empty()), "{failed}");
    let seen = runners(&base).await;
    assert!(seen.contains(&("a".into(), v2b.0.display().to_string())), "{seen:?}");
    let still = send(&base, &session_a, "after-failure", "after failure").await;
    assert!(still.to_string().contains("confirmed"), "{still}");
    assert!(trace_lines(&root).iter().any(|l| l == "v2b a send after failure"));
    write_list(&root, &[&a2b, &b, &c, &d]);
    wait_for(&root, "a back on v2b", || is_current(&root, "a", &v2b.0).then_some(()));

    // 5. The broken runner of d is fixed, and the list is touched: d comes up.
    fs::copy(FIXTURE, root.join("runner-broken.py")).unwrap();
    write_list(&root, &[&a2b, &b, &c, &d]);
    wait_for(&root, "d current", || is_current(&root, "d", &broken.0).then_some(()));
    assert!(pid_of(&root, "d").is_some());

    // 6. A restart with the same arguments and list brings v2b and c back.
    drop(herder);
    let herder = spawn(&root, &[&a1, &b, &d], &list, &sso);
    let base = herder.base.clone();
    wait_for(&root, "a after restart", || is_current(&root, "a", &v2b.0).then_some(()));
    wait_for(&root, "c after restart", || is_current(&root, "c", &v1.0).then_some(()));
    let seen = runners(&base).await;
    assert!(seen.contains(&("c".into(), v1.0.display().to_string())), "{seen:?}");
    assert!(seen.contains(&("a".into(), v2b.0.display().to_string())), "{seen:?}");
}

/// The only adapter is down at start and comes up later. Everything that answers for the process
/// must follow it, and the session pages ask for the owner although there is one adapter so far.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_only_adapter_comes_up_later_and_serves_every_route() {
    let dir = tempfile::Builder::new()
        .prefix("adapter-refresh-sole-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (db, gate) = seed(&root);
    let broken = runner(&root, "broken", Some("import sys\nsys.exit(4)\n"));
    let d = profile(&root, &db, &gate, "d", "d", "node-d", &broken);
    fs::create_dir_all(root.join("pids")).unwrap();
    let list = write_list(&root, &[&d]);
    let config = root.join("auth.json");
    private(&config, r#"{"mode":"none"}"#);
    let sso_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sso = format!("http://{}/check", sso_listener.local_addr().unwrap());
    let check = |headers: axum::http::HeaderMap| async move {
        let status = if headers.contains_key("cookie") { StatusCode::NO_CONTENT } else { StatusCode::UNAUTHORIZED };
        (status, [("X-GPTAdmin-User", "owner")])
    };
    tokio::spawn(async move { axum::serve(sso_listener, Router::new().fallback(check)).await });
    let herder = spawn_with(&root, &[&d], &list, &sso, &["--auth-config", config.to_str().unwrap()]);
    wait_for(&root, "d failed", || row(&root, "d").filter(|r| r["state"] == "failed"));

    let client = reqwest::Client::new();
    let anonymous = client.get(format!("{}/api/sessions", herder.base)).send().await.unwrap();
    assert_eq!(anonymous.status(), 401, "sessions are open to anyone");

    fs::copy(FIXTURE, root.join("runner-broken.py")).unwrap();
    write_list(&root, &[&d]);
    wait_for(&root, "d current", || is_current(&root, "d", &broken.0).then_some(()));
    // The first listing after the start may come before the sessions are read, so ask again.
    let started = Instant::now();
    loop {
        let fleet = client
            .get(format!("{}/api/fleet/sessions", herder.base))
            .header(reqwest::header::COOKIE, "owner=test")
            .send()
            .await
            .unwrap();
        assert!(fleet.status().is_success(), "{}", fleet.status());
        let body = fleet.text().await.unwrap();
        if body.contains("http-session") {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "fleet listing still asks the old owner: {body}");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// Live 26.12.2026: at every restart of herder all runners were killed two seconds after the stop began, because herder
/// left without a word to them. A runner is told that its input has ended, finishes the call in hand and cleans up. One that
/// herder itself had killed before (`c`, its answer was too long) is not waited for. At 23:07 an open page of herder held the
/// stop for 22 s and the runners got what was left: such a page is ended with the signal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_runners_finish_their_work_before_herder_leaves() {
    let dir = tempfile::Builder::new().prefix("farewell-").tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (db, gate) = seed(&root);
    let cleaning = format!(
        "{}\ntime.sleep(1)\n(home / f\"cleaned-{{instance}}\").write_text(\"yes\")\n",
        include_str!("fixtures/refresh_adapter.py")
    );
    let tidy = runner(&root, "v1", Some(&cleaning));
    let a = profile(&root, &db, &gate, "a", "a", "node-a", &tidy);
    let b = profile(&root, &db, &gate, "b", "b", "node-b", &tidy);
    let garbled = include_str!("fixtures/refresh_adapter.py")
        .replace("        result = [session]\n", "        print(\"x\" * (5 << 20), flush=True)\n        continue\n");
    let c = profile(&root, &db, &gate, "c", "c", "node-c", &runner(&root, "garbled", Some(&garbled)));
    let list = write_list(&root, &[&a, &b, &c]);
    let sso_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sso = format!("http://{}/check", sso_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let check = || async { (StatusCode::NO_CONTENT, [("X-GPTAdmin-User", "owner")]) };
        axum::serve(sso_listener, Router::new().fallback(check)).await.unwrap();
    });
    let mut herder = spawn(&root, &[&a, &b, &c], &list, &sso);
    for instance in ["a", "b", "c"] {
        wait_for(&root, "the runner", || pid_of(&root, instance));
    }
    let killed = pid_of(&root, "c").unwrap().to_string();
    tool(&herder.base, "session_list", json!({"instance_ref": "c"})).await;
    wait_for(&root, "the end of c", || {
        let alive = Command::new("kill").args(["-0", &killed]).stderr(Stdio::null()).status().unwrap().success();
        (!alive).then_some(())
    });
    let page = reqwest::Client::new()
        .get(format!("{}/api/events/stream", herder.base))
        .header(reqwest::header::COOKIE, "owner=test")
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    // The signal of the live unit (KillSignal=SIGINT, only to herder itself).
    assert!(Command::new("kill").args(["-INT", &herder.child.id().to_string()]).status().unwrap().success());
    let log = || fs::read_to_string(root.join("herder.log")).unwrap();
    let cleaned = |instance: &str| root.join(format!("cleaned-{instance}")).exists();
    wait_for(&root, "the end of the runners", || {
        (cleaned("a") && cleaned("b") || herder.child.try_wait().unwrap().is_some()).then_some(())
    });
    assert!(cleaned("a") && cleaned("b"), "cut off:\n{}", log());
    wait_for(&root, "herder's exit", || herder.child.try_wait().unwrap());
    assert!(!log().contains("HTTP deadline"), "the page held the stop:\n{}", log());
    page.text().await.expect("the page's stream is ended in order, not cut off");
    assert!(log().contains("still there: []"), "{}", log());
}

#[path = "adapter_refresh/profile_ahap_page.rs"]
mod profile_ahap_page;
