//! Real launcher, isolated private authority, curl and a loopback-only test issuer.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Child, Command, Stdio},
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A client that keeps its own copy of the tool list, as OpenCode does, watches for changes
/// and must read the list again from every new herder process.
async fn watch_tools(addr: &str) -> reqwest::Response {
    let meta = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}});
    let ask = |method: &str, params: Value| {
        reqwest::Client::new()
            .post(format!("http://{addr}/mcp"))
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", method)
            .json(&json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}))
            .send()
    };
    let discovered = ask("server/discover", json!({"_meta": meta})).await.unwrap();
    let discovered: Value = discovered.json().await.unwrap();
    assert_eq!(discovered["result"]["capabilities"]["tools"]["listChanged"], true, "{discovered}");
    let wanted = json!({"_meta": meta, "notifications": {"toolsListChanged": true}});
    let mut stream = ask("subscriptions/listen", wanted).await.unwrap();
    assert_eq!(stream.status(), 200);
    let mut seen = String::new();
    while !seen.contains("notifications/tools/list_changed") {
        let next = tokio::time::timeout(std::time::Duration::from_secs(10), stream.chunk());
        let bytes = next.await.expect("news about tools").unwrap().expect("an open stream");
        seen.push_str(&String::from_utf8_lossy(&bytes));
    }
    assert!(seen.contains("notifications/subscriptions/acknowledged"), "{seen}");
    stream
}

#[tokio::test]
async fn mounted_chats_returns_query_projection() {
    panel(false, false, false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn production_preserves_panel_mcp_and_preflight() {
    panel(true, false, false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restored_embedded_opencode_binds_the_original_generation() {
    panel(true, true, false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crashed_delayed_http_claim_recovers_on_restart() {
    panel(true, true, true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crashed_starting_endpoint_recovers_without_herder_restart() {
    panel(true, true, false, true).await;
}

// Keep the small sessionless HTTP contract suite in the fast CI target as well.
mod initialize_http;

#[cfg(target_os = "linux")]
#[path = "fixtures/codex_cold.rs"]
mod codex_cold;

fn authority() -> tempfile::TempDir {
    let root = tempfile::Builder::new()
        .prefix("herder-http-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let db = root.path().join("state.db");
    drop(Writer::create_file(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    for (version, sql) in [
        (
            1,
            include_str!("../../herder/src/store/migration_v1_v2.sql"),
        ),
        (
            2,
            include_str!("../../herder/src/store/migration_v2_v3.sql"),
        ),
    ] {
        conn.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            move |_| Ok(version),
        )
        .unwrap();
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);
    let gate = root.path().join("gate");
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&gate)
        .unwrap();
    let meta = file.metadata().unwrap();
    let pin = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
    let mut writer = Writer::open_file(&db).unwrap();
    writer
        .initialize_fresh_stop_authority(&pin, "generation", "fixture")
        .unwrap();
    writer.migrate_search_v4(&pin).unwrap();
    drop(pin);
    root
}

// Only the synthetic endpoint is a separate process. Herder and the test SSO
// stay alive when it exits. Use the same routes as the existing delayed fixture.
fn fake_native_app(ready: std::sync::Arc<std::sync::atomic::AtomicBool>) -> axum::Router {
    use axum::{Json, Router, routing::get};
    use std::sync::atomic::Ordering;
    let endpoint = ready;
    Router::new().route("/openapi.json",get(move || {
            let up = endpoint.load(Ordering::SeqCst);
            async move {
                if !up { return Err(axum::http::StatusCode::SERVICE_UNAVAILABLE); }
                Ok(Json(json!({"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}})))
            }
        }))
            .route("/check",get(|headers:axum::http::HeaderMap|async move{
                let who=if headers["cookie"]=="reader=test" {"test-reader"} else if headers["cookie"]=="other=test" {"test-other"} else {"test-owner"};
                (axum::http::StatusCode::NO_CONTENT,[("X-GPTAdmin-User",who)])}))
            .route("/api/event",get(||async{axum::response::Sse::new(futures_util::stream::pending::<Result<axum::response::sse::Event,std::convert::Infallible>>())}))
            .route("/api/session",get(||async{Json(json!([]))}))
            .route("/api/session/active",get(||async{Json(json!({}))}))
}

#[tokio::test]
#[ignore = "spawned only by the endpoint crash fixture"]
async fn fake_native_endpoint_child() {
    let Ok(address) = std::env::var("HERDER_TEST_FAKE_NATIVE_ADDRESS") else { return };
    let address: std::net::SocketAddr = address.parse().unwrap();
    assert!(address.ip().is_loopback());
    let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
        matches!(std::env::var("HERDER_TEST_FAKE_NATIVE_READY").as_deref(), Ok("1")),
    ));
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    eprintln!("fake-native-listening: {}", listener.local_addr().unwrap());
    axum::serve(listener, fake_native_app(ready)).await.unwrap();
}

fn spawn_fake_endpoint(address: &str, ready: bool) -> (Server, String) {
    let mut child = Server(Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("HERDER_TEST_FAKE_NATIVE_ADDRESS", address)
        .env("HERDER_TEST_FAKE_NATIVE_READY", if ready { "1" } else { "0" })
        .args(["--ignored", "--exact", "fake_native_endpoint_child", "--nocapture"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn().unwrap());
    let logs = BufReader::new(child.0.stderr.take().unwrap()).lines().map(Result::unwrap);
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in logs {
            if let Some(address) = line.strip_prefix("fake-native-listening: ") {
                let _ = send.send(address.to_owned());
            }
            eprintln!("{line}");
        }
    });
    let address = receive.recv_timeout(std::time::Duration::from_secs(10))
        .expect("fixture endpoint failed to bind");
    (child, address)
}

async fn panel(production: bool, delayed: bool, crash: bool, endpoint_crash: bool) {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    let ready = Arc::new(AtomicBool::new(!delayed));
    let root = authority();
    let db = root.path().join("state.db");
    let gate = root.path().join("gate");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    fs::copy(fixtures.join("adapter.py"), root.path().join("adapter.py")).unwrap();
    let profile = root.path().join("owner.json");
    use std::os::unix::fs::PermissionsExt;
    let cfg = json!({"database": db,"gate": gate,"generation":"generation","owner":{"kind":"chatgpt","principal":"test-owner","node":"http-node","instance":"fixture","code_home":root.path(),"cwd":root.path(),"executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":root.path().join("adapter.py"),"ahap_env":{"AHAP_BROWSER_PAGE_ID":"fixture"}}});
    fs::write(&profile, cfg.to_string()).unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_herder-http"));
    cmd.env_clear().env("PATH", "/usr/bin:/bin");
    let state = root.path().join("autopilot");
    let mut endpoint_child = endpoint_crash.then(|| spawn_fake_endpoint("127.0.0.1:0", false));
    let native = if production {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = fake_native_app(ready.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let second = root.path().join("native.json");
        cmd.env("AGENT_HERDER_SSO_CHECK_URL", format!("{url}/check"))
            .env("AGENT_HERDER_SSO_READER", "test-reader");
        let native_url = endpoint_child.as_ref()
            .map(|(_, address)| format!("http://{address}"))
            .unwrap_or_else(|| url.clone());
        let mut other = cfg.clone();
        // The script would exit immediately. Only the native route can answer discovery.
        other["owner"] = json!({"kind":"opencode","principal":"test-owner","node":"http-node","instance":"native","code_home":root.path(),"cwd":root.path(),"executable":fs::canonicalize("/usr/bin/true").unwrap(),"ahap_script":root.path().join("adapter.py"),"ahap_base_url":native_url});
        fs::write(&second, other.to_string()).unwrap();
        fs::set_permissions(&second, fs::Permissions::from_mode(0o600)).unwrap();
        fs::create_dir(&state).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            state.join("unfinished-sessions.json"),
            r#"{"version":1,"sessions":[]}"#,
        )
        .unwrap();
        cmd.env("AGENT_HERDER_PRODUCTION_OWNER", "rust")
            .env("AGENT_HERDER_AUTOPILOT_STATE_DIR", &state);
        Some((task, second))
    } else {
        None
    };
    cmd.args(["--listen", "127.0.0.1:0", "--trusted-owner-profile"])
        .arg(profile);
    if let Some((_, path)) = &native {
        cmd.arg("--trusted-owner-profile").arg(path);
    }
    let mut server = Server(
        cmd.env("HOME", root.path())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut logs = BufReader::new(server.0.stderr.take().unwrap())
        .lines()
        .map(Result::unwrap);
    let line = logs
        .by_ref()
        .inspect(|s| eprintln!("{s}"))
        .find(|s| s.starts_with("herder-http: listening on "))
        .expect("fixture did not start");
    std::thread::spawn(move || {
        for line in logs {
            eprintln!("{line}");
        }
    });
    let addr = line
        .trim()
        .strip_prefix("herder-http: listening on ")
        .unwrap_or_else(|| panic!("fixture startup: {line}"));
    if delayed {
        use herder::application::adapter_lease::{Phase, Store};
        let store = Store::new(&state, "http-node", "native").unwrap();
        let before = store.load().unwrap();
        assert_eq!(before.phase, Phase::Starting);
        let report: Value = reqwest::get(format!("http://{addr}/api/preflight"))
            .await.unwrap().json().await.unwrap();
        assert_eq!(report["production"]["adapters"], json!([]));
        if crash {
            assert!(herder::cli::launcher::claim_panel(&state, None).is_err());
            server.0.kill().unwrap();
            server.0.wait().unwrap();
            assert_eq!(store.load().unwrap(), before);
            ready.store(true, Ordering::SeqCst);
            server = Server(cmd.spawn().unwrap());
            let logs = BufReader::new(server.0.stderr.take().unwrap()).lines();
            for line in logs {
                let line = line.unwrap();
                eprintln!("{line}");
                if line.starts_with("herder-http: listening on ") {
                    break;
                }
            }
            let next = store.load().unwrap();
            assert_eq!(next.phase, Phase::PanelActive);
            assert_eq!(next.generation, before.generation + 1);
            native.unwrap().0.abort();
            return;
        }
        let herder_pid = server.0.id();
        if let Some((mut endpoint, address)) = endpoint_child.take() {
            assert_ne!(endpoint.0.id(), herder_pid);
            assert!(endpoint.0.try_wait().unwrap().is_none());
            assert_eq!(reqwest::get(format!("http://{address}/openapi.json"))
                .await.unwrap().status(), 503);
            assert!(herder::cli::launcher::claim_panel(&state, None).is_err());
            endpoint.0.kill().unwrap();
            assert!(!endpoint.0.wait().unwrap().success());
            assert!(server.0.try_wait().unwrap().is_none());
            assert!(tokio::net::TcpStream::connect(address.as_str()).await.is_err());
            assert_eq!(store.load().unwrap(), before);
            assert!(herder::cli::launcher::claim_panel(&state, None).is_err());
            let (restored, actual) = spawn_fake_endpoint(&address, true);
            assert_eq!(actual, address);
            endpoint_child = Some((restored, actual));
        } else {
            ready.store(true, Ordering::SeqCst);
        }
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            // The panel is published under the journal lock: on a busy machine a held lock means "not yet".
            loop {
                match store.load() {
                    Ok(journal) if journal.phase == Phase::PanelActive => break,
                    Err(error) if error.kind() != std::io::ErrorKind::WouldBlock => panic!("journal: {error}"),
                    _ => {}
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }).await.expect("original process did not bind restored OpenCode");
        assert_eq!(store.load().unwrap().generation, before.generation);
        assert_eq!(server.0.id(), herder_pid);
        assert!(server.0.try_wait().unwrap().is_none());
        assert!(herder::cli::launcher::claim_panel(&state, None).is_err());
    }
    let response = reqwest::Client::new()
        .get(format!(
            "http://{addr}/api/fleet/chats?search=target&limit=1"
        ))
        .header("Cookie", "owner=test")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let page: Value = response.json().await.unwrap();
    assert_eq!(page["sessions"], json!([]));
    assert_eq!(page["applied"]["search"], "target");
    assert_eq!(page["counts"]["total"], 0);
    if let Some((task, _)) = native {
        // The sign-in for checking the page may look, and may not act.
        let ask = |method: reqwest::Method, path: &str, cookie: &str| {
            reqwest::Client::new()
                .request(method, format!("http://{addr}{path}"))
                .header("Cookie", cookie)
                .send()
        };
        use reqwest::Method;
        for (method, path, cookie, code) in [
            (Method::GET, "/api/fleet/chats?limit=1", "reader=test", 200),
            (Method::POST, "/api/sessions/rescan", "reader=test", 401),
            (Method::GET, "/api/fleet/chats?limit=1", "other=test", 401),
        ] {
            let answer = ask(method, path, cookie).await.unwrap();
            assert_eq!(answer.status(), code, "{path} {cookie}");
        }
        let report: Value = reqwest::get(format!("http://{addr}/api/preflight"))
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(report["instances"].as_array().unwrap().len(), 2);
        assert_eq!(report["production"]["launcher"], "rust", "{report}");
        assert_eq!(
            report["production"]["adapters"].as_array().unwrap().len(),
            1
        );
        assert_eq!(report["production"]["adapters"][0]["instance"], "native");
        if delayed {
            if endpoint_crash {
                let (endpoint, _) = endpoint_child.as_mut().unwrap();
                assert!(endpoint.0.try_wait().unwrap().is_none());
                assert!(server.0.try_wait().unwrap().is_none());
                let store = herder::application::adapter_lease::Store::new(&state, "http-node", "native").unwrap();
                assert_eq!(report["production"]["adapters"][0]["generation"], store.load().unwrap().generation);
            }
            task.abort();
            return;
        }
        assert!(herder::cli::launcher::claim_panel(&state, None).is_err());
        let store =
            herder::application::adapter_lease::Store::new(&state, "http-node", "native").unwrap();
        let j = store.load().unwrap();
        assert_eq!(j.generation, 1);
        assert_eq!(
            j.phase,
            herder::application::adapter_lease::Phase::PanelActive
        );
        assert!(
            state
                .join("unfinished-sessions.json.lock.lock/rust-owner")
                .exists()
        );
        let response=reqwest::Client::new().post(format!("http://{addr}/mcp")).header("accept","application/json, text/event-stream").json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert!(response.text().await.unwrap().contains("serverInfo"));
        // A forced process exit leaves PanelActive on disk, but releases the
        // launcher lock. Only the next exclusive owner can retire that generation.
        server.0.kill().unwrap();
        server.0.wait().unwrap();
        assert_eq!(store.load().unwrap(), j);
        server = Server(cmd.spawn().unwrap());
        let mut restarted = BufReader::new(server.0.stderr.take().unwrap()).lines();
        let addr = restarted
            .by_ref()
            .map(Result::unwrap)
            .find_map(|s| Some(s.strip_prefix("herder-http: listening on ")?.trim().to_owned()))
            .unwrap();
        let mut watched = watch_tools(&addr).await;
        let next = store.load().unwrap();
        assert_eq!(next.generation, j.generation + 1);
        assert_eq!(
            next.phase,
            herder::application::adapter_lease::Phase::PanelActive
        );
        assert!(
            Command::new("kill")
                .args(["-TERM", &server.0.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let stopping = std::time::Instant::now();
        assert!(server.0.wait().unwrap().success());
        assert!(stopping.elapsed().as_secs() < 10, "an open stream must not hold the restart");
        while let Ok(Some(_)) = watched.chunk().await {}
        assert_eq!(
            store.load().unwrap().phase,
            herder::application::adapter_lease::Phase::Stopped
        );
        assert!(herder::cli::launcher::claim_panel(&state, None).is_ok());
        task.abort();
        return;
    }
    let models = reqwest::get(format!("http://{addr}/api/models?harness=chatgpt"))
        .await
        .unwrap();
    assert!(matches!(models.status().as_u16(), 200 | 501));
    if models.status() == 200 {
        let models: serde_json::Value = models.json().await.unwrap();
        assert!(models["models"].is_array());
    }
}
