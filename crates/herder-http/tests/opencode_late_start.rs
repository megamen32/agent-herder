//! A native OpenCode server that is not up yet when herder-http starts comes up by itself:
//! herder keeps trying in the background, the other owners serve meanwhile, and the late
//! instance answers session_list without a second herder restart.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use axum::{Json, Router, http::StatusCode};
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

struct Herder(Child);

impl Drop for Herder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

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

/// A native OpenCode server with one session, named after the instance.
async fn opencode(listener: tokio::net::TcpListener, session: &'static str) {
    let api = move |uri: axum::http::Uri| async move {
        let row = json!({"id":session,"projectID":"p","location":{"directory":"/work"},
            "time":{"created":1,"updated":2}});
        let body = match uri.path() {
            "/openapi.json" => json!({"openapi":"3.1.0",
                "paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}}),
            "/api/session" => json!({"data":[row],"cursor":{}}),
            path if path.starts_with("/api/session/ses_") && !path[13..].contains('/') => json!({"data":row}),
            _ => json!({"data":[],"cursor":{}}),
        };
        (StatusCode::OK, Json(body))
    };
    axum::serve(listener, Router::new().fallback(api)).await.unwrap();
}

fn profile(root: &Path, db: &Path, gate: &Path, node: &str, endpoint: &str) -> PathBuf {
    let path = root.join(format!("{node}.json"));
    let cfg = json!({"database":db,"gate":gate,"generation":"generation",
        "owner":{"kind":"opencode","principal":"owner","node":node,"instance":node,
            "code_home":root,"cwd":root,"executable":fs::canonicalize("/usr/bin/python3").unwrap(),
            "ahap_base_url":endpoint}});
    fs::write(&path, cfg.to_string()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

async fn session_list(base: &str, node: &str) -> Value {
    let answer = reqwest::Client::new()
        .post(format!("{base}/mcp"))
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"session_list","arguments":{"node_ref":node},"_meta":{}}}))
        .send()
        .await
        .unwrap();
    let body = answer.text().await.unwrap();
    serde_json::from_str(&body).unwrap_or(Value::String(body))
}

/// The owner of the node answered session_list from its native server, not from a fallback.
fn served(listed: &Value) -> bool {
    let content = &listed["result"]["structuredContent"];
    listed["result"]["isError"] != json!(true)
        && content["native_coverage_complete"] == json!(true)
        && content["limitations"] == json!([])
}

/// Polls session_list of one node until its owner serves it, or fails with the log.
async fn until_listed(root: &Path, base: &str, node: &str, within: Duration) -> Duration {
    let started = Instant::now();
    loop {
        let listed = session_list(base, node).await;
        if served(&listed) {
            return started.elapsed();
        }
        if started.elapsed() > within {
            let log = fs::read_to_string(root.join("herder.log")).unwrap_or_default();
            panic!("{node} never served session_list: {listed}\nlog:\n{log}");
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_opencode_comes_up_without_restart() {
    let dir = tempfile::Builder::new().prefix("oc-late-")
        .tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (db, gate) = seed(&root);
    // The late server's port refuses connections until the server starts below.
    let late_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let steady = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let steady_url = format!("http://{}", steady.local_addr().unwrap());
    tokio::spawn(opencode(steady, "ses_Steady"));
    let sso = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sso_url = format!("http://{}/check", sso.local_addr().unwrap());
    tokio::spawn(async move {
        let check = || async { (StatusCode::NO_CONTENT, [("X-GPTAdmin-User", "owner")]) };
        axum::serve(sso, Router::new().fallback(check)).await.unwrap();
    });
    let profiles = [
        profile(&root, &db, &gate, "late", &format!("http://{late_port}")),
        profile(&root, &db, &gate, "steady", &steady_url),
    ];
    let log = fs::File::create(root.join("herder.log")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_herder-http"));
    command.env_clear().env("PATH", "/usr/bin:/bin").env("TMPDIR", &root).env("HOME", &root)
        .env("AGENT_HERDER_SSO_CHECK_URL", &sso_url).env("AGENT_HERDER_SSO_OWNER", "owner")
        .args(["--listen", "127.0.0.1:0"]);
    for path in &profiles {
        command.arg("--trusted-owner-profile").arg(path);
    }
    let _herder = Herder(command.stdout(Stdio::null()).stderr(log).spawn().unwrap());
    let started = Instant::now();
    let base = loop {
        let text = fs::read_to_string(root.join("herder.log")).unwrap_or_default();
        if let Some(address) = text.lines().find_map(|line| line.strip_prefix("herder-http: listening on ")) {
            break format!("http://{address}");
        }
        assert!(started.elapsed() < Duration::from_secs(60), "herder did not listen:\n{text}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // The other owner serves while the late one cannot be reached.
    until_listed(&root, &base, "steady", Duration::from_secs(20)).await;
    let down = session_list(&base, "late").await;
    assert!(!served(&down), "late served before its server started: {down}");
    // Longer than any startup retry: only a background retry can bring it up now.
    tokio::time::sleep(Duration::from_secs(6)).await;
    let late = tokio::net::TcpListener::bind(late_port).await.unwrap();
    tokio::spawn(opencode(late, "ses_Late"));
    until_listed(&root, &base, "late", Duration::from_secs(60)).await;
    until_listed(&root, &base, "steady", Duration::from_secs(5)).await;
}
