//! External boundary: herder ↔ meshd private socket ↔ remote herder service socket.
//!
//! `FakeMeshd` reproduces mesh-core 7753f6f exactly where herder touches it:
//! `src/bin/service.rs` (`GET /v1/peers`, `POST /v1/send`, 502 `send_failed`)
//! and `src/named_service.rs::forward` (envelope `{"peer","task_id","body"}`
//! written to the mapped socket, write half shut, one JSON read through EOF).
//! The iroh hop between the two daemons is mesh-core's own responsibility.
#![cfg(unix)]
use herder::application::fleet::meshd::{MeshdClient, MeshdFailure, service, wire};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

const CALLER: &str = "a0968b5d578d85b719291952306b602aa4f50fe4ec6e314168d1a1d23b8a4410";
const REMOTE: &str = "ab56f645792b4e4a0c93745ba5b252f468087b8087447ec06d975e62e1b94504";
const SILENT: &str = "fa581eb600dbf719785660953ea6c1840e8e302506aefd50367bec7c12f6d894";
const STRANGER: &str = "d6b8e2f65cf7dda61861ba1a2f18bbc7622727bd2208e5f6db0c968b829cc54c";

/// One daemon pair collapsed into a single socket: the caller's meshd, whose
/// roster contains `peers`, and each peer's `[services] herder = <socket>`.
struct FakeMeshd {
    caller: &'static str,
    peers: BTreeMap<String, PathBuf>,
    /// How long the next replies travel back; later ones arrive at once.
    trips: Mutex<Vec<Duration>>,
}

async fn http(stream: &mut UnixStream, status: &str, value: Value) {
    let body = serde_json::to_vec(&value).unwrap();
    let head = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(&body).await;
}

async fn forward(path: &Path, caller: &str, request: &Value) -> anyhow_free::Result<Vec<u8>> {
    let mut stream = UnixStream::connect(path).await?;
    let envelope = json!({"peer":caller,"task_id":request["task_id"],"body":request["body"]});
    stream.write_all(&serde_json::to_vec(&envelope)?).await?;
    stream.shutdown().await?;
    let mut reply = Vec::new();
    (&mut stream).take(wire::LIMIT as u64 + 1).read_to_end(&mut reply).await?;
    if reply.len() > wire::LIMIT { return Err("reply too large".into()); }
    serde_json::from_slice::<Value>(&reply)?;
    Ok(reply)
}

mod anyhow_free { pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>; }

impl FakeMeshd {
    async fn serve(self, listener: UnixListener) {
        let this = Arc::new(self);
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let this = this.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, body) = loop {
                    let n = stream.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8(buf[..i].to_vec()).unwrap();
                        let length = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map(|v| v.parse::<usize>().unwrap()).unwrap_or(0);
                        let mut body = buf[i + 4..].to_vec();
                        while body.len() < length { let n = stream.read(&mut chunk).await.unwrap(); body.extend_from_slice(&chunk[..n]); }
                        break (head, body);
                    }
                    if n == 0 { return; }
                };
                let line = head.lines().next().unwrap().to_owned();
                if line == "GET /v1/status HTTP/1.1" {
                    let names = [(REMOTE, "server-44"), (SILENT, "server-88"), (CALLER, "server-100")];
                    let nodes: Vec<Value> = names.iter().map(|(id, name)| json!({"name":name,"node_id":id})).collect();
                    return http(&mut stream, "200 OK", json!({"node_id":this.caller,"roster":{"nodes":nodes}})).await;
                }
                if line == "GET /v1/peers HTTP/1.1" {
                    return http(&mut stream, "200 OK", json!({"peers": this.peers.keys().collect::<Vec<_>>()})).await;
                }
                assert_eq!(line, "POST /v1/send HTTP/1.1");
                assert!(head.contains("Content-Type: application/json"));
                assert!(body.len() <= 128 * 1024);
                let request: Value = serde_json::from_slice(&body).unwrap();
                let result = async {
                    let peer = request["peer"].as_str().ok_or("peer")?;
                    let path = this.peers.get(peer).ok_or("unknown peer")?;
                    if request["service"] != "herder" { return Err("unknown service".into()); }
                    let trip = this.trips.lock().unwrap().pop().unwrap_or_default();
                    let exchange = async {
                        let reply = forward(path, this.caller, &request).await;
                        tokio::time::sleep(trip).await;
                        reply
                    };
                    let reply = tokio::time::timeout(Duration::from_secs(3), exchange).await.map_err(|_| "deadline")??;
                    Ok::<_, Box<dyn std::error::Error + Send + Sync>>(serde_json::from_slice::<Value>(&reply)?)
                }.await;
                match result {
                    Ok(value) => http(&mut stream, "200 OK", value).await,
                    Err(_) => http(&mut stream, "502 Bad Gateway", json!({"error":"send_failed"})).await,
                }
            });
        }
    }
}

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// Starts the remote herder service and the caller's meshd in a fresh tempdir.
async fn fleet(allowed: &[&str], delay: Duration) -> (tempfile::TempDir, MeshdClient, Calls) {
    fleet_over(allowed, delay, vec![]).await
}

async fn fleet_over(allowed: &[&str], delay: Duration, trips: Vec<Duration>) -> (tempfile::TempDir, MeshdClient, Calls) {
    let dir = tempfile::tempdir().unwrap();
    let service_path = dir.path().join("herder.sock");
    let core_path = dir.path().join("core.sock");
    let calls: Calls = Arc::default();
    let seen = calls.clone();
    let dispatch: service::Dispatch = Arc::new(move |tool, args| {
        seen.lock().unwrap().push((tool.clone(), args.clone()));
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            match tool.as_str() {
                "session_list" => Ok(json!({"sessions":[{"id":"s1"}],"echo":args})),
                "session_stop" => Err("human_stop_active"),
                "deliver_message" => Ok(json!({"accepted":true})),
                _ => Err("unsupported"),
            }
        })
    });
    let allowed: BTreeSet<String> = allowed.iter().map(|s| s.to_string()).collect();
    tokio::spawn(service::serve(service::bind(&service_path).unwrap(), allowed, dispatch));
    // SILENT is a roster member whose meshd has no `herder` service.
    let silent = dir.path().join("absent-herder.sock");
    let meshd = FakeMeshd { caller: CALLER, peers: BTreeMap::from([(REMOTE.to_string(), service_path), (SILENT.to_string(), silent)]), trips: Mutex::new(trips) };
    tokio::spawn(meshd.serve(UnixListener::bind(&core_path).unwrap()));
    (dir, MeshdClient::new(core_path), calls)
}

#[tokio::test]
async fn a_peer_is_called_by_its_roster_key_through_meshd() {
    let (_dir, client, calls) = fleet(&[CALLER], Duration::ZERO).await;
    let result = client.call(REMOTE, "session_list", &json!({"limit":2})).await.unwrap();
    assert_eq!(result, json!({"sessions":[{"id":"s1"}],"echo":{"limit":2}}));
    assert_eq!(calls.lock().unwrap().as_slice(), &[("session_list".to_string(), json!({"limit":2}))]);
    // A repeated read is a fresh call, not meshd's cached receipt.
    client.call(REMOTE, "session_list", &json!({"limit":2})).await.unwrap();
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn remote_refusals_come_back_as_fleet_codes() {
    let (_dir, client, _) = fleet(&[], Duration::ZERO).await;
    assert_eq!(client.call(REMOTE, "session_stop", &json!({})).await, Err(MeshdFailure::Refused("human_stop_active")));
}

#[tokio::test]
async fn a_key_outside_the_roster_is_never_sent() {
    let (_dir, client, calls) = fleet(&[], Duration::ZERO).await;
    assert_eq!(client.call(STRANGER, "session_list", &json!({})).await, Err(MeshdFailure::PeerUnknown));
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_service_allowlist_refuses_other_roster_members() {
    let (_dir, client, calls) = fleet(&[STRANGER], Duration::ZERO).await;
    assert_eq!(client.call(REMOTE, "session_list", &json!({})).await, Err(MeshdFailure::Refused("fleet_permission_denied")));
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_missing_daemon_is_reported_before_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let client = MeshdClient::new(dir.path().join("absent.sock"));
    let failure = client.call(REMOTE, "session_list", &json!({})).await.unwrap_err();
    assert_eq!(failure, MeshdFailure::Unavailable);
    assert!(failure.before_dispatch());
}

#[tokio::test]
async fn a_slow_owner_answers_with_a_deadline_inside_meshd_three_seconds() {
    let (_dir, client, _) = fleet(&[], Duration::from_secs(4)).await;
    let started = std::time::Instant::now();
    assert_eq!(client.call(REMOTE, "discover_instances", &json!({})).await, Err(MeshdFailure::Refused("fleet_read_deadline")));
    assert!(started.elapsed() < Duration::from_secs(3));
}

/// Live between server-88 and server-100: with a second of delay on the link the
/// word that a read is still running came after meshd had given up, and all chats
/// of that instance vanished from the other machine.
#[tokio::test]
async fn a_slow_read_survives_a_link_that_loses_the_word_that_it_runs() {
    let late = Duration::from_secs(1);
    let (_dir, client, calls) = fleet_over(&[], Duration::from_secs(4), vec![late, late]).await;
    let reply = client.call(REMOTE, "session_list", &json!({})).await;
    assert_eq!(reply.map(|reply| reply["sessions"][0]["id"].clone()), Ok(json!("s1")));
    assert_eq!(calls.lock().unwrap().len(), 1, "the same read is asked about, not started again");
}

#[tokio::test]
async fn a_write_reaches_the_owner_once_after_the_service_answers_a_ping() {
    let (_dir, client, calls) = fleet(&[], Duration::ZERO).await;
    let args = json!({"idempotency_key":"k1","message":"hi"});
    assert_eq!(client.call(REMOTE, "deliver_message", &args).await, Ok(json!({"accepted":true})));
    assert_eq!(calls.lock().unwrap().as_slice(), &[("deliver_message".to_string(), args)]);
}

#[tokio::test]
async fn a_write_to_a_node_without_a_herder_service_is_known_unsent() {
    let (_dir, client, _) = fleet(&[], Duration::ZERO).await;
    let failure = client.call(SILENT, "deliver_message", &json!({})).await.unwrap_err();
    assert_eq!(failure, MeshdFailure::NoService);
    assert!(failure.before_dispatch());
    // A read there fails as an ordinary send failure, which reads may retry elsewhere.
    assert_eq!(client.call(SILENT, "session_list", &json!({})).await, Err(MeshdFailure::SendFailed));
}

#[tokio::test]
async fn hosts_are_found_by_their_roster_name_and_fall_back_with_a_warning() {
    use herder::application::fleet::meshd::route;
    let (_dir, client, calls) = fleet(&[], Duration::ZERO).await;
    let fallback = || async { Ok(json!("fallback")) };
    let direct = route(Some(&client), "server-44", "session_list", &json!({}), Some("HTTPS"), fallback).await.unwrap();
    assert_eq!(direct["sessions"][0]["id"], "s1");
    assert_eq!(calls.lock().unwrap().len(), 1);
    // server-88 has no herder service: a read takes the explicit fallback.
    assert_eq!(route(Some(&client), "roomhacker-server-88", "session_list", &json!({}), Some("HTTPS"), fallback).await, Ok(json!("fallback")));
    // A write there is known unsent, so the fallback is safe too.
    assert_eq!(route(Some(&client), "roomhacker-server-88", "deliver_message", &json!({}), Some("HTTPS"), fallback).await, Ok(json!("fallback")));
    // Without a fallback the meshd code is reported, never a silent success.
    assert_eq!(route(Some(&client), "roomhacker-server-88", "deliver_message", &json!({}), None, fallback).await, Err("meshd_no_herder_service"));
    // No local daemon at all: fallback, with the warning.
    assert_eq!(route(None, "server-44", "deliver_message", &json!({}), Some("HTTPS"), fallback).await, Ok(json!("fallback")));
}
