//! Real herder-http, a fake Notice Place that is down at first and a fake SSO.
//! The owner's subscribe answers at once; Notice Place gets every new and
//! every removed subscription later, in order, and a restart loses nothing.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use axum::{Json, Router, http::{HeaderMap, Method, StatusCode}, routing::{any, get}};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const TOKEN: &str = "np-relay-fixture-token-7f3a";

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Default)]
struct NoticePlace {
    up: bool,
    failed: usize,
    /// (method, endpoint, name) of every accepted request, in arrival order.
    log: Vec<(String, String, String)>,
}

fn authority() -> tempfile::TempDir {
    let root = tempfile::Builder::new()
        .prefix("herder-push-relay-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let db = root.path().join("state.db");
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
    let gate = root.path().join("gate");
    let file = OpenOptions::new().create_new(true).write(true).mode(0o600).open(&gate).unwrap();
    let meta = file.metadata().unwrap();
    let pin = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
    let mut writer = Writer::open_file(&db).unwrap();
    writer.initialize_fresh_stop_authority(&pin, "generation", "fixture").unwrap();
    writer.migrate_search_v4(&pin).unwrap();
    drop(pin);
    root
}

fn fake_world(state: Arc<Mutex<NoticePlace>>) -> Router {
    let relay = move |method: Method, headers: HeaderMap, body: axum::body::Bytes| {
        let state = state.clone();
        async move {
            let mut np = state.lock().unwrap();
            if !np.up {
                np.failed += 1;
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
            let body: Value = serde_json::from_slice(&body).unwrap();
            let endpoint = body["endpoint"].as_str().unwrap().to_owned();
            if method == Method::POST {
                assert_eq!(body["keys"]["p256dh"].as_str().unwrap().len(), 87, "{body}");
                assert_eq!(body["keys"]["auth"].as_str().unwrap().len(), 22, "{body}");
            }
            let name = body["name"].as_str().unwrap_or_default().to_owned();
            np.log.push((method.to_string(), endpoint, name));
            Ok(Json(json!({"ok": true})))
        }
    };
    Router::new()
        .route("/v1/push/subscriptions", any(relay))
        .route("/check", get(|| async { (StatusCode::NO_CONTENT, [("X-GPTAdmin-User", "test-owner")]) }))
}

fn subscription(endpoint: &str, name: &str) -> Value {
    use web_push_native::p256::elliptic_curve::sec1::ToSec1Point;
    let private = web_push_native::p256::SecretKey::from_slice(&[2_u8; 32]).unwrap();
    json!({"name": name, "endpoint": endpoint, "expirationTime": null, "keys": {
        "p256dh": URL_SAFE_NO_PAD.encode(private.public_key().to_sec1_point(false).as_bytes()),
        "auth": URL_SAFE_NO_PAD.encode([7_u8; 16])}})
}

struct Herder {
    _server: Server,
    addr: String,
}

fn start(root: &Path, push: &Path, world: &str, logs: Arc<Mutex<Vec<String>>>) -> Herder {
    let profile = root.join("owner.json");
    if !profile.exists() {
        fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/adapter.py"), root.join("adapter.py")).unwrap();
        let cfg = json!({"database": root.join("state.db"),"gate": root.join("gate"),"generation":"generation","owner":{"kind":"chatgpt","principal":"test-owner","node":"http-node","instance":"fixture","code_home":root,"cwd":root,"executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":root.join("adapter.py"),"ahap_env":{"AHAP_BROWSER_PAGE_ID":"fixture"}}});
        fs::write(&profile, cfg.to_string()).unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let token = root.join("np-token");
    if !token.exists() {
        fs::write(&token, format!("{TOKEN}\n")).unwrap();
        fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_herder-http"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("AGENT_HERDER_SSO_CHECK_URL", format!("http://{world}/check"))
            .env("AGENT_HERDER_WEB_PUSH_DIR", push)
            .env("AGENT_HERDER_NOTICE_PLACE_URL", format!("http://{world}"))
            .env("AGENT_HERDER_NOTICE_PLACE_TOKEN_FILE", &token)
            .args(["--listen", "127.0.0.1:0", "--trusted-owner-profile"])
            .arg(&profile)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut lines = BufReader::new(server.0.stderr.take().unwrap()).lines().map(Result::unwrap);
    let line = lines
        .by_ref()
        .inspect(|s| {
            eprintln!("{s}");
            logs.lock().unwrap().push(s.clone());
        })
        .find(|s| s.starts_with("herder-http: listening on "))
        .expect("herder did not start");
    let sink = logs.clone();
    std::thread::spawn(move || {
        for line in lines {
            eprintln!("{line}");
            sink.lock().unwrap().push(line);
        }
    });
    let addr = line.trim().strip_prefix("herder-http: listening on ").unwrap().to_owned();
    Herder { _server: server, addr }
}

async fn call(herder: &Herder, method: Method, body: Value) -> (StatusCode, Duration) {
    let began = Instant::now();
    let response = reqwest::Client::new()
        .request(method, format!("http://{}/api/human-questions/push/subscriptions", herder.addr))
        .header("cookie", "owner=test")
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    assert!(status.is_success(), "{status} {text}");
    (StatusCode::from_u16(status.as_u16()).unwrap(), began.elapsed())
}

async fn until(state: &Arc<Mutex<NoticePlace>>, what: &str, done: impl Fn(&NoticePlace) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done(&*state.lock().unwrap()) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}: {:?}", state.lock().unwrap().log);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn ops(np: &NoticePlace, endpoint: &str) -> Vec<String> {
    np.log.iter().filter(|(_, e, _)| e == endpoint).map(|(m, _, _)| m.clone()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subscriptions_reach_notice_place_in_order_after_it_comes_back_and_survive_restart() {
    let root = authority();
    let push: PathBuf = root.path().join("push");
    fs::create_dir(&push).unwrap();
    fs::set_permissions(&push, fs::Permissions::from_mode(0o700)).unwrap();
    let push = fs::canonicalize(push).unwrap();
    let state = Arc::new(Mutex::new(NoticePlace::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let world = listener.local_addr().unwrap().to_string();
    let app = fake_world(state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let logs = Arc::new(Mutex::new(Vec::new()));

    let phone = "https://fcm.googleapis.com/fcm/send/relay-phone";
    let laptop = "https://fcm.googleapis.com/fcm/send/relay-laptop";
    let tablet = "https://fcm.googleapis.com/fcm/send/relay-tablet";
    let old = "https://fcm.googleapis.com/fcm/send/relay-old";

    let herder = start(root.path(), &push, &world, logs.clone());
    // Notice Place is down: the owner's tap still answers at once.
    let (_, took) = call(&herder, Method::POST, subscription(phone, "Телефон")).await;
    assert!(took < Duration::from_secs(2), "subscribe waited {took:?}");
    until(&state, "a failed attempt", |np| np.failed >= 1).await;
    // A device added and removed while it is down must never come back.
    call(&herder, Method::POST, subscription(laptop, "Ноутбук")).await;
    call(&herder, Method::DELETE, json!({"endpoint": laptop})).await;
    state.lock().unwrap().up = true;
    until(&state, "the phone subscription", |np| ops(np, phone) == ["POST"]).await;
    assert_eq!(state.lock().unwrap().log.iter().find(|(_, e, _)| e == phone).unwrap().2, "Телефон");
    until(&state, "the laptop settles", |np| ops(np, laptop).last().map(String::as_str) == Some("DELETE")).await;
    // The removal arrives after the subscription, in order.
    call(&herder, Method::DELETE, json!({"endpoint": phone})).await;
    until(&state, "the phone removal", |np| ops(np, phone) == ["POST", "DELETE"]).await;

    // While Notice Place is down again, one device comes and one goes; then herder restarts.
    call(&herder, Method::POST, subscription(old, "Старый")).await;
    until(&state, "the old device", |np| ops(np, old) == ["POST"]).await;
    state.lock().unwrap().up = false;
    call(&herder, Method::POST, subscription(tablet, "Планшет")).await;
    call(&herder, Method::DELETE, json!({"endpoint": old})).await;
    drop(herder);
    state.lock().unwrap().up = true;
    let herder = start(root.path(), &push, &world, logs.clone());
    until(&state, "the tablet after restart", |np| ops(np, tablet).contains(&"POST".to_owned())).await;
    until(&state, "the old removal after restart", |np| ops(np, old) == ["POST", "DELETE"]).await;
    // Removed devices are never revived by the start-up pass.
    tokio::time::sleep(Duration::from_secs(3)).await;
    {
        let np = state.lock().unwrap();
        for gone in [phone, laptop, old] {
            assert_eq!(ops(&np, gone).last().map(String::as_str), Some("DELETE"), "{gone}: {:?}", np.log);
        }
    }
    drop(herder);
    // Endpoints and the token never reach the logs.
    for line in logs.lock().unwrap().iter() {
        assert!(!line.contains("fcm.googleapis.com") && !line.contains(TOKEN), "leaked: {line}");
    }
}
