#![cfg(target_os = "linux")]
use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

#[derive(Default)]
struct Native {
    writes: Mutex<Vec<Value>>,
    opening: Notify,
    resume: Notify,
}
struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires built OpenCode AHAP binaries and dist"]
async fn live_handoff() {
    handoff(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires built OpenCode AHAP binaries and dist"]
async fn production_handoff() {
    handoff(true).await;
}

async fn handoff(production: bool) {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let peer = Arc::new(Native::default());
    let app=Router::new()
        .route("/openapi.json",get(|State(n):State<Arc<Native>>|async move{
            n.opening.notify_one(); n.resume.notified().await;
            Json(json!({"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}}))
        }))
        .route("/api/config",get(||async{Json(json!({}))}))
        .route("/api/session/active",get(||async{Json(json!({"ses_25":{"type":"idle"}}))}))
        .route("/api/session/ses_25",get(||async{Json(json!({"id":"ses_25","projectID":"p","title":"fixture","location":{"directory":"/fixture"},"time":{"created":1710000000000_i64,"updated":1710000000000_i64}}))}))
        .route("/api/session/ses_25/permission",get(||async{Json(json!([]))}))
        .route("/api/session/ses_25/message",get(|State(n):State<Arc<Native>>|async move{
            let rows:Vec<_>=n.writes.lock().unwrap().iter().enumerate().map(|(i,w)|json!({"id":format!("msg_{i}"),"type":"user","sessionID":"ses_25","content":[{"type":"text","text":w["text"]}]})).collect();
            Json(json!({"data":rows}))
        }))
        .route("/api/session/ses_25/prompt",post(|State(n):State<Arc<Native>>,Json(v):Json<Value>|async move{
            let mut writes=n.writes.lock().unwrap();
            let id=format!("msg_{}",writes.len());
            writes.push(v);
            Json(json!({"id":id,"admitted":true,"admission":"accepted","sessionId":"ses_25"}))
        })).with_state(peer.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let host = std::env::var("TEST_HOST").unwrap();
    let script = std::env::var_os("OPENCODE_TS_RUNNER")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../dist/ahap-opencode-runner.js")
        })
        .canonicalize()
        .unwrap();
    let profile = root.join("profile.json");
    let mut config = json!({"host":host,"instance":"isolated","state":root,"session":"ses_25","harness":"opencode",
        "ts":{"harness":"opencode","command":std::env::var("NODE_BINARY").unwrap(),"args":[script],"env":{"HOME":root,"AHAP_OPENCODE_BASE_URL":url}},
        "rust":{"harness":"opencode","command":std::env::var("OPENCODE_AHAP_BINARY").unwrap(),"env":{"HOME":root,"AHAP_HOST_ID":host,"AHAP_INSTANCE_ID":"isolated","OPENCODE_URL":url}}});
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_herder-http"));
    cmd.env_clear();
    if production {
        config["adapter_backend"] = json!("ts");
        cmd.env("AGENT_HERDER_PRODUCTION_OWNER", "rust");
    }
    std::fs::write(&profile, config.to_string()).unwrap();
    std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut daemon = Daemon(
        cmd.current_dir(root)
            .env("HOME", root)
            .env("HERDER_LEASE_DIR", root)
            .env("CODEX_HOME", root)
            .env("TMPDIR", root)
            .arg(if production {
                "--production-adapter-profile"
            } else {
                "--isolated-adapter-profile"
            })
            .arg(profile)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let line = BufReader::new(daemon.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let boot: Value = serde_json::from_str(&line).unwrap();
    let boot = if production {
        assert!(boot.get("token").is_none());
        serde_json::from_reader(std::fs::File::open(root.join("profile-access.json")).unwrap())
            .unwrap()
    } else {
        boot
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .unwrap();
    let health = client
        .get(format!(
            "http://{}/health",
            boot["address"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(health.json::<Value>().await.unwrap(), json!({"ok":true}));
    let call = |data: Value| {
        let req = client
            .post(format!(
                "http://{}/profile",
                boot["address"].as_str().unwrap()
            ))
            .bearer_auth(boot["token"].as_str().unwrap())
            .json(&data);
        async move {
            req.send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    let check = |v: Value, b: &str, g: u64| {
        assert_eq!(v["session"]["id"], "ses_25");
        assert_eq!(v["generation"], g);
        assert_eq!(v["backend"], b);
    };
    check(call(json!({"op":"read"})).await, "ts", 1);
    let switch = tokio::spawn(call(json!({"op":"switch","adapter_backend":"rust"})));
    tokio::time::timeout(std::time::Duration::from_secs(10), peer.opening.notified())
        .await
        .unwrap();
    let send = json!({"op":"send","input":"input-25","message":"isolated"});
    let write = tokio::spawn(call(send.clone()));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while call(json!({"op":"waiting"})).await["waiting"] == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    peer.resume.notify_one();
    check(switch.await.unwrap(), "rust", 2);
    let receipt = write.await.unwrap();
    assert_eq!(receipt["generation"], 2);
    let events = call(json!({"op":"events"})).await;
    assert_eq!(events.as_array().unwrap().len(), 1);
    assert_eq!(events[0]["id"], "msg_0");
    check(
        call(json!({"op":"switch","adapter_backend":"ts"})).await,
        "ts",
        3,
    );
    assert_eq!(call(send).await, receipt);
    assert_eq!(call(json!({"op":"events"})).await, json!([]));
    assert_eq!(peer.writes.lock().unwrap().len(), 1);
    assert_eq!(
        peer.writes.lock().unwrap()[0]["metadata"]["agentHerderInputId"],
        "input-25"
    );
    let after = call(json!({"op":"send","input":"after-25","message":"after rollback"})).await;
    assert_eq!(after["generation"], 3);
    assert_eq!(after["backend"], "ts");
    let events = call(json!({"op":"events"})).await;
    assert_eq!(events.as_array().unwrap().len(), 1);
    assert_eq!(events[0]["id"], "msg_1");
    assert_eq!(peer.writes.lock().unwrap().len(), 2);
    call(json!({"op":"stop"})).await;
    assert!(daemon.0.wait().unwrap().success());
    assert!(!root.join("profile-access.json").exists());
    let j = herder::application::adapter_lease::Store::new(root, &host, "isolated")
        .unwrap()
        .load()
        .unwrap();
    assert_eq!((j.aliases.len(), j.receipts.len(), j.cursor), (1, 2, 2));
    server.abort();
}
