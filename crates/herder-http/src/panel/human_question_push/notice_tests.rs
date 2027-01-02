//! Outer test of the owner notices: the real Web Push channel against a fake
//! push service that decrypts every message, the notice routes behind a real
//! TCP listener, and a fake owner that gives sessions, questions and takes a
//! delivered message. The question inbox and the session listing are the
//! fake harness's rows, fed to the same `look` the loop calls.
use super::*;
use crate::panel::owner_notices::{routes::{routes, Notified}, Notices};
use herder::application::owner_notices::model::UNKNOWN_MARK;
use axum::extract::Path as UrlPath;
use herder::{
    application::scoped_stop::{mcp_task_server::ScopedTaskServer, ScopedAuthority},
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::{catalog, transport::{ApplicationFuture, ApplicationPort}},
};
use rmcp::model::CallToolResult;
use std::collections::BTreeSet;

/// Two hours ago by the wall clock: the page keeps «Закончили» for 24 hours
/// of real time, the loop's own times are passed in.
fn t() -> i64 {
    static T0: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *T0.get_or_init(|| now() - 7200)
}
const SOURCE: &str = "codex:h:i";

/// The fake owner: resolves the session of a chosen option and records each
/// delivery by its request.
#[derive(Default)]
struct Owner {
    delivered: Mutex<Vec<String>>,
    rejected: Mutex<Vec<String>>,
    reject_next: std::sync::atomic::AtomicBool,
    confirm_delivery: std::sync::atomic::AtomicBool,
    wait_released: std::sync::atomic::AtomicBool,
}
impl ApplicationPort for Owner {
    fn call<'a>(&'a self, _: &'a herder::auth::identity::ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            match request {
                catalog::Request::Session(catalog::Session::Resolve { native_session_id, .. }) => {
                    Some(CallToolResult::structured(json!({"session_ref":"session:f","complete":true,"owner":{
                        "instance_ref":"fixture-instance","node_ref":"h","harness":"codex","native_session_id":native_session_id}})))
                }
                catalog::Request::Automation(catalog::Automation::WaitStatus { native_session_id, node_ref, .. }) => {
                    let blocked = native_session_id == "w" && !self.wait_released.load(std::sync::atomic::Ordering::Relaxed);
                    assert_eq!(node_ref.as_deref(), Some("h"));
                    Some(CallToolResult::structured(json!({
                        "version":1,"configured":true,"complete":true,"blocked":blocked,
                        "reason":if blocked {"canonical_wait_active"} else {"no_canonical_wait"},
                        "ruleRefs":if blocked {vec!["wait-rule:w"]} else {vec![]},
                    })))
                }
                catalog::Request::Deliver(catalog::Deliver::Receipt { session_ref, request_key, .. }) => {
                    if self.rejected.lock().unwrap().contains(&request_key) {
                        return Some(CallToolResult::structured(json!({
                            "complete":true,"found":true,"session_ref":session_ref,"request_key":request_key,
                            "state":"rejected","task_result":{"native_submit":"definitely_not_sent","reason":"fixture refusal"},
                        })));
                    }
                    let found = self.delivered.lock().unwrap().iter().any(|d| d.contains(&request_key));
                    let state = if self.confirm_delivery.load(std::sync::atomic::Ordering::Relaxed) {
                        "confirmed"
                    } else {
                        "admitted"
                    };
                    Some(CallToolResult::structured(json!({
                        "complete": true, "found": found, "session_ref": session_ref,
                        "request_key": request_key, "state": state,
                    })))
                }
                catalog::Request::Deliver(catalog::Deliver::Session { message, request_key, .. }) => {
                    if request_key.ends_with(":1") {
                        let mut rejected = self.rejected.lock().unwrap();
                        assert!(!rejected.contains(&request_key), "a rejected key was submitted again");
                        rejected.push(request_key);
                        return Some(CallToolResult::structured_error(json!({"code":"adapter_refused"})));
                    }
                    if self.reject_next.swap(false, std::sync::atomic::Ordering::Relaxed) {
                        return Some(CallToolResult::structured_error(json!({"code":"delivery_unavailable"})));
                    }
                    self.delivered.lock().unwrap().push(format!("{request_key}: {message}"));
                    // Codex/OpenCode report this outcome on Admission, before a
                    // keyed receipt becomes confirmed. Model that real response.
                    Some(CallToolResult::structured(json!({"outcome":"confirmed","native_id":"fixture-admission"})))
                }
                _ => Some(CallToolResult::structured(json!({}))),
            }
        })
    }
}

#[derive(Default)]
struct Service {
    /// (device path, decrypted message), in arrival order.
    log: Vec<(String, Value)>,
    down: BTreeSet<String>,
}

fn device(endpoint: &str) -> Subscription {
    use web_push_native::p256::elliptic_curve::sec1::ToSec1Point;
    let private = web_push_native::p256::SecretKey::from_slice(&[2_u8; 32]).unwrap();
    Subscription { name: "Device".into(), endpoint: endpoint.into(), expiration_time: None, keys: Keys {
        p256dh: URL_SAFE_NO_PAD.encode(private.public_key().to_sec1_point(false).as_bytes()),
        auth: URL_SAFE_NO_PAD.encode([7_u8; 16]) } }
}

fn session(id: &str, status: &str, by: &str, at: i64) -> Value {
    json!({"id":id,"hostId":"h","harness":"codex","status":status,"title":"Release review","cwd":"/w/agent-herder",
        "lastActivity":at*1000,"lastMessage":format!("Done {id}."),"startedBy":{"by":by,"reason":"x"}})
}
fn question(id: &str, native: &str) -> Value {
    json!({"id":id,"origin":SOURCE,"source":"codex","kind":"user","status":"pending","read_only":false,"title":"Release?",
        "asked_at":chrono::DateTime::from_timestamp(t() + 10, 0).unwrap().to_rfc3339(),"session":{"hostId":"h","harness":"codex","nativeSessionId":native},
        "fields":[{"id":"answer","question":"Ship it?","options":[{"label":"Yes"},{"label":"No"}],"multi":false,"allow_free_text":false}]})
}

struct World {
    push: Push,
    panel: Panel,
    notices: Arc<Notices>,
    service: Arc<Mutex<Service>>,
    subs: Vec<Subscription>,
}
impl World {
    /// One loop tick at `now`, as `Push::tick` does it with these rows.
    async fn tick(&self, inbox: &[Value], sessions: &[Value], now: i64) {
        let value = json!({"questions":inbox,"sources":[SOURCE],"failed_sources":[]});
        let messages: Vec<(String, Value)> = inbox.iter().filter_map(|r| push_message(r, true)).collect();
        let read = read_of(&value, &messages);
        let seen = {
            let store = self.push.store.lock().unwrap();
            store.record(&self.push.owner, &read, now).unwrap();
            store.seen(&self.push.owner).unwrap()
        };
        self.notices.look_observed(&self.panel, &value, sessions, &|id| seen.get(id).copied(), now).await;
        channel::deliver(&self.push, &self.notices, &self.subs, &messages.into_iter().collect(), now).await;
    }
    /// (device path, push id, body or `close`) of what came since the last take.
    fn take(&self) -> Vec<(String, String, String)> {
        let log = std::mem::take(&mut self.service.lock().unwrap().log);
        log.into_iter().map(|(path, m)| {
            let body = m["notification"]["body"].as_str().unwrap_or("").to_owned();
            (path, m["id"].as_str().unwrap_or("").to_owned(), if m["kind"] == "close" { "close".into() } else { body })
        }).collect()
    }
}

fn ids(log: &[(String, String, String)]) -> Vec<(String, String)> {
    let mut v: Vec<_> = log.iter().map(|(p, i, _)| (p.clone(), i.clone())).collect();
    v.sort();
    v
}
fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut v: Vec<_> = items.iter().map(|(p, i)| ((*p).to_owned(), (*i).to_owned())).collect();
    v.sort();
    v
}

async fn fake_push_service(service: Arc<Mutex<Service>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route("/{*path}", post(move |UrlPath(path): UrlPath<String>, body: axum::body::Bytes| {
        let state = service.clone();
        async move {
            let private = web_push_native::p256::SecretKey::from_slice(&[2_u8; 32]).unwrap();
            let bytes = web_push_native::decrypt(body.to_vec(), &private, &[7_u8; 16]).unwrap();
            let mut s = state.lock().unwrap();
            if s.down.contains(&path) { return StatusCode::INTERNAL_SERVER_ERROR; }
            s.log.push((path, serde_json::from_slice(&bytes).unwrap()));
            StatusCode::CREATED
        }
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

/// The notice routes of herder-http behind a real listener, over a panel
/// whose owner is the fake.
async fn notice_server(dir: &std::path::Path, owner: Arc<Owner>, notices: Arc<Notices>) -> (String, Panel) {
    let authority = Arc::new(ScopedAuthority::new(dir.join("db"), dir.join("gate"), "fixture".into()).unwrap());
    let server = Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("fixture-owner".into()) }), None),
        vec![], authority, owner));
    let panel = Panel { sources: crate::panel::fixed_sources(vec![crate::panel::Source::new("fixture-instance", "h", "codex", server.clone())]),
        server: server.into(), harness: "codex".into(), host: "h".into() };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = routes(Notified { panel: panel.clone(), notices: Some(notices) });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, panel)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_rule_of_the_owner_notices_at_the_outer_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(Mutex::new(Service::default()));
    let base = fake_push_service(service.clone()).await;
    let key = ES256KeyPair::from_bytes(&[1_u8; 32]).unwrap();
    let public_key = URL_SAFE_NO_PAD.encode(key.public_key().public_key().to_bytes_uncompressed());
    let push = Push { owner: "owner".into(), key, public_key: public_key.clone(), subject: "mailto:fixture@example.invalid".into(),
        store: Mutex::new(Store::new(Connection::open(dir.path().join("push.sqlite")).unwrap()).unwrap()),
        http: reqwest::Client::builder().no_proxy().build().unwrap(), service: Some(base) };
    let subs = vec![device("https://fcm.googleapis.com/fcm/send/phone"), device("https://fcm.googleapis.com/fcm/send/laptop")];
    for sub in &subs { assert_eq!(push.store.lock().unwrap().save("owner", &public_key, sub, t() - 100).unwrap(), Save::Saved); }
    let open = || Arc::new(Notices::open(dir.path().join("notices"), t()).unwrap());
    let notices = open();
    let owner = Arc::new(Owner::default());
    let (page, panel) = notice_server(dir.path(), owner.clone(), notices.clone()).await;
    let mut world = World { push, panel, notices, service: service.clone(), subs };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = |path: &str, body: Value| client.post(format!("{page}{path}")).json(&body).send();
    let (phone, laptop) = ("fcm/send/phone", "fcm/send/laptop");
    let mut child = session("a", "idle", "agent", t() - 5000);
    child["meta"] = json!({"parentSessionKey":"codex:lead"});
    let sessions = vec![
        session("p", "idle", "owner", t() + 20), session("f", "idle", "owner", t() + 20), session("lead", "idle", "owner", t() - 5000),
        session("w", "idle", "owner", t() + 20), child, session("u", "idle", "unknown", t() + 20), session("s", "stopped", "owner", t() + 20), session("o", "idle", "owner", t() - 1000),
    ];

    // The first look takes the baseline: nothing waits yet.
    world.tick(&[], &sessions, t()).await;
    assert!(world.take().is_empty());
    // The owner's question, an agent's with a known lead, an unknown one.
    let mut inbox = vec![question("codex:q-owner", "p"), question("codex:q-agent", "a"), question("codex:q-unknown", "u")];
    world.tick(&inbox, &sessions, t() + 30).await;
    let log = world.take();
    assert_eq!(ids(&log), pairs(&[(laptop, "codex:q-owner"), (laptop, "codex:q-unknown"), (phone, "codex:q-owner"), (phone, "codex:q-unknown")]),
        "owner's and unknown ring at once on every device; the agent's waits");
    assert!(log.iter().filter(|l| l.1 == "codex:q-unknown").all(|l| l.2.starts_with(UNKNOWN_MARK)), "{log:?}");
    world.tick(&inbox, &sessions, t() + 60).await;
    assert!(world.take().is_empty(), "nothing twice");

    // «Не моя» on the page: that session never rings again.
    let silenced: Value = post("/api/owner-notices/silence", json!({"id":"codex:q-unknown"})).await.unwrap().json().await.unwrap();
    assert_eq!(silenced["ok"], true);
    inbox.push(question("codex:q-unknown-2", "u"));
    world.tick(&inbox, &sessions, t() + 90).await;
    let log = world.take();
    assert!(log.iter().all(|l| l.1 != "codex:q-unknown-2"), "silenced for good: {log:?}");

    // The other thread offers ways to continue; then the quiet minutes pass.
    let extra = json!({"hostId":"h","harness":"codex","sessionId":"f","summary":"PR merged, release next.",
        "options":[{"label":"Выпустить","text":"Release it now."},{"label":"Подождать","text":"Wait for CI."}]});
    assert!(post("/api/owner-notices/extra", extra).await.unwrap().status().is_success());
    world.tick(&inbox, &sessions, t() + 20 + 180).await;
    let ends: Vec<_> = world.take().into_iter().filter(|l| l.1.starts_with("notice:")).collect();
    assert_eq!(ends.len(), 2, "one end on two devices; none for the waiting, agent, unknown, stopped or old sessions: {ends:?}");
    assert!(ends.iter().all(|l| l.2 == "PR merged, release next."), "{ends:?}");

    // An answer on one device closes it on the others.
    inbox.retain(|q| q["id"] != "codex:q-owner");
    world.tick(&inbox, &sessions, t() + 300).await;
    // (The owner's session «p» is quiet now with no open question: its end rings too.)
    let closes: Vec<_> = world.take().into_iter().filter(|l| l.2 == "close").collect();
    assert_eq!(ids(&closes), pairs(&[(laptop, "codex:q-owner"), (phone, "codex:q-owner")]));

    // The page: open questions on top, «Закончили» with its options and session.
    let shown: Value = client.get(format!("{page}/api/owner-notices")).send().await.unwrap().json().await.unwrap();
    assert!(shown["questions"].as_array().unwrap().iter().any(|q| q["id"] == "codex:q-agent"), "{shown}");
    let end = shown["finished"].as_array().unwrap().iter().find(|n| n["target"]["sessionId"] == "f").unwrap();
    assert_eq!(end["options"][0]["label"], "Выпустить");
    assert_eq!(end["target"], json!({"hostId":"h","harness":"codex","sessionId":"f"}));
    assert_eq!(end["project"], "agent-herder");
    let end_id = end["id"].as_str().unwrap().to_owned();
    // A durable before-send rejection unlocks the other option on both devices.
    for _ in 0..2 {
        let failed: Value = post("/api/owner-notices/choose", json!({"id":end_id,"index":1})).await.unwrap().json().await.unwrap();
        assert_eq!(failed["status"], "failed", "{failed}");
        assert_eq!(failed["can_choose_again"], true, "{failed}");
        assert_eq!(failed["reason"], "fixture refusal", "{failed}");
    }
    let shown: Value = client.get(format!("{page}/api/owner-notices")).send().await.unwrap().json().await.unwrap();
    let rejected = shown["finished"].as_array().unwrap().iter().find(|n| n["id"] == end_id).unwrap();
    assert_eq!(rejected["state"], "open");
    assert!(rejected["chosen"].is_null(), "{rejected}");

    // An error without durable no-send proof leaves the choice reserved.
    owner.reject_next.store(true, std::sync::atomic::Ordering::Relaxed);
    let response = post("/api/owner-notices/choose", json!({"id":end_id,"index":0})).await.unwrap();
    assert!(!response.status().is_success());
    let shown: Value = client.get(format!("{page}/api/owner-notices")).send().await.unwrap().json().await.unwrap();
    let pending = shown["finished"].as_array().unwrap().iter().find(|n| n["id"] == end_id).unwrap();
    assert_eq!(pending["chosen"], 0);
    assert_eq!(pending["state"], "open");
    world.tick(&inbox, &sessions, t() + 305).await;
    assert!(world.take().is_empty(), "a refused delivery must not close the pushes");

    // Retry an unused key once. Neither the unconfirmed response nor its
    // admitted receipt closes the notice or submits the option a second time.
    for _ in 0..2 {
        let pending: Value = post("/api/owner-notices/choose", json!({"id":end_id,"index":0})).await.unwrap().json().await.unwrap();
        assert_eq!(pending["status"], "pending", "{pending}");
    }
    let shown: Value = client.get(format!("{page}/api/owner-notices")).send().await.unwrap().json().await.unwrap();
    let pending = shown["finished"].as_array().unwrap().iter().find(|n| n["id"] == end_id).unwrap();
    assert_eq!(pending["state"], "open");
    world.tick(&inbox, &sessions, t() + 307).await;
    assert!(world.take().is_empty(), "admission alone must not close the pushes");

    owner.confirm_delivery.store(true, std::sync::atomic::Ordering::Relaxed);
    for _ in 0..2 {
        let chosen: Value = post("/api/owner-notices/choose", json!({"id":end_id,"index":0})).await.unwrap().json().await.unwrap();
        assert_eq!(chosen["status"], "answered", "{chosen}");
    }
    let other: Value = post("/api/owner-notices/choose", json!({"id":end_id,"index":1})).await.unwrap().json().await.unwrap();
    assert_eq!(other["status"], "already_closed");
    let delivered = owner.delivered.lock().unwrap().clone();
    assert_eq!(delivered.len(), 1, "one delivery, one request key: {delivered:?}");
    assert!(delivered.iter().all(|d| d.contains("Release it now.") && d.contains(&format!("{end_id}:0"))), "{delivered:?}");

    // Chosen on the page: the end notice leaves the devices too.
    world.tick(&inbox, &sessions, t() + 310).await;
    let closed = world.take();
    assert_eq!(closed.len(), 2, "{closed:?}");
    assert!(closed.iter().all(|l| l.2 == "close" && l.1.starts_with("notice:")), "{closed:?}");

    // A restart repeats nothing.
    world.notices = open();
    world.tick(&inbox, &sessions, t() + 320).await;
    assert!(world.take().is_empty(), "restart repeats nothing");

    // Releasing the canonical wait lets the owner hear the same turn once.
    owner.wait_released.store(true, std::sync::atomic::Ordering::Relaxed);
    world.tick(&inbox, &sessions, t() + 330).await;
    let ends = world.take();
    assert_eq!(ends.len(), 2, "{ends:?}");
    assert!(ends.iter().all(|l| l.2 == "Done w."), "{ends:?}");

    // The agent's question rings after agent_minutes.
    world.tick(&inbox, &sessions, t() + 10 + 3600).await;
    assert_eq!(ids(&world.take()), pairs(&[(laptop, "codex:q-agent"), (phone, "codex:q-agent")]));

    // A failing device holds up only itself and gets it on a later look.
    service.lock().unwrap().down.insert(laptop.to_owned());
    inbox.push(question("codex:q-late", "p"));
    world.tick(&inbox, &sessions, t() + 4000).await;
    assert_eq!(ids(&world.take()), pairs(&[(phone, "codex:q-late")]));
    service.lock().unwrap().down.clear();
    world.tick(&inbox, &sessions, t() + 4100).await;
    assert_eq!(ids(&world.take()), pairs(&[(laptop, "codex:q-late")]));
}
