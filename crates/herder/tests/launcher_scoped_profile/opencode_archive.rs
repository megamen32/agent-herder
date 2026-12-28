use super::{fake_opencode::Request, *};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const ENGINE: &str = "native-opencode";

#[test]
fn delivery_restores_only_archived_sessions_and_survives_a_failed_restore() {
    for (archived, status) in [(true, 204), (false, 204), (true, 500)] {
        let writes = Archives::default();
        let seen = writes.clone();
        let port = fake_opencode::start(move |request| {
            match (request.method.as_str(), request.target.as_str()) {
                ("GET", "/api/session/ses_Interrupted") if archived => {
                    let mut session = fake_opencode::session(fake_opencode::SESSION);
                    session["time"]["archived"] = json!(1020);
                    Some((200, json!({"data":session})))
                }
                ("PATCH", _) => {
                    archive(request, &seen);
                    Some((status, Value::Null))
                }
                ("POST", "/api/session/ses_Interrupted/prompt") => {
                    seen.lock().unwrap().push("prompt".into());
                    Some((200, json!({"data":{"id":"msg_Followup",
                        "sessionID":fake_opencode::SESSION,"delivery":"queue"}})))
                }
                _ => None,
            }
        });
        let f = Fixture::new();
        let (mut owner, session) = start_opencode_owner(&f, fake_opencode::SESSION, port);
        let reply = call_opencode_fixture(&mut owner.0, "deliver_message", json!({
            "session_ref":session,"request_key":"follow-up","mode":"queue","message":"continue"
        }));
        let mut expected = vec!["prompt"];
        if archived {
            expected.insert(0, r#"ses_Interrupted {"archived":false}"#);
        }
        assert_eq!(*writes.lock().unwrap(), expected, "{archived} {status} {reply}");
    }
}

type Archives = Arc<Mutex<Vec<String>>>;

/// OpenCode 2.6.7: 204 without a body, also when the session is in that state already.
fn archive(request: &Request, archives: &Archives) -> Option<fake_opencode::Reply> {
    (request.method == "PATCH").then(|| {
        let id = request.target.rsplit('/').next().unwrap_or_default();
        archives.lock().unwrap().push(format!("{id} {}", request.body));
        (204, Value::Null)
    })
}

/// A server where a new session answers its first prompt at once.
fn answering_worker(archives: &Archives) -> u16 {
    let seen = archives.clone();
    answering_worker_with(move |request| archive(request, &seen))
}

fn answering_worker_with(other: impl FnMut(&Request) -> Option<fake_opencode::Reply> + Send + 'static) -> u16 {
    answering_worker_observed(other, |_| {})
}

fn answering_worker_observed(mut other: impl FnMut(&Request) -> Option<fake_opencode::Reply> + Send + 'static,
    mut created: impl FnMut(&Value) + Send + 'static) -> u16 {
    let mut messages = json!([]);
    fake_opencode::start(move |request| match (request.method.as_str(), request.target.as_str()) {
        ("POST", "/api/session") => {
            created(&request.body);
            Some((200, json!({"data":{"id":"ses_Child"}})))
        }
        ("POST", "/api/session/ses_Child/prompt") => {
            let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
            messages = json!([
                {"type":"assistant","id":"msg_Answer","content":[{"type":"text","text":"child answer"}],
                 "finish":"stop","time":{"created":at + 1,"completed":at + 1}},
                {"type":"user","id":"msg_Prompt","text":"work","time":{"created":at}}]);
            Some((200, json!({"data":{"id":"msg_Prompt","sessionID":"ses_Child","delivery":"queue"}})))
        }
        ("GET", target) if target.starts_with("/api/session/ses_Child/message") => {
            Some((200, json!({"data":messages})))
        }
        _ => other(request),
    })
}

/// Starts one `ask` on the first owner.
fn start_ask(owner: &mut std::process::Child, ask: &str) -> Value {
    let source = format!("export default async function main() {{ return await {ask}; }}");
    let saved = call_opencode_fixture(owner, "workflow_save",
        json!({"name":"one-ask","source":source,"triggers":[],"instance_ref":ENGINE}));
    assert_eq!(saved["workflow"]["revision"], 1, "{saved}");
    call_opencode_fixture(owner, "workflow_run", json!({"name":"one-ask","args":"{}","instance_ref":ENGINE}))
}

/// Runs one `ask` and returns what was archived.
fn archived_by_ask(owner: &mut std::process::Child, ask: &str, archives: &Archives) -> Vec<String> {
    let started = start_ask(owner, ask);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut run = Value::Null;
    while Instant::now() < deadline && (run["state"] != "completed" || archives.lock().unwrap().is_empty()) {
        thread::sleep(Duration::from_millis(100));
        let read = json!({"run_id":started["run_id"],"instance_ref":ENGINE});
        run = call_opencode_fixture(owner, "workflow_status", read)["run"].clone();
    }
    assert_eq!(run["result"], "child answer", "{started} {run}");
    archives.lock().unwrap().clone()
}

/// A finished OpenCode session keeps its prompt cache warm for an hour and pays
/// for it; an archived one does not.
#[test]
fn a_worker_is_archived_once_after_its_answer() {
    let archives = Archives::default();
    let f = Fixture::new();
    let (mut owner, _) = start_opencode_owner(&f, fake_opencode::SESSION, answering_worker(&archives));
    assert_eq!(archived_by_ask(&mut owner.0, "ask('work')", &archives), [r#"ses_Child {"archived":true}"#]);
}

#[test]
fn a_worker_of_another_instance_is_archived_too() {
    let archives = Archives::default();
    let (engine, worker) = (Fixture::new(), Fixture::new());
    write_opencode_profile(&engine, "native-opencode", fake_opencode::SESSION, fake_opencode::start(|_| None));
    write_opencode_profile(&worker, "other-opencode", fake_opencode::SESSION, answering_worker(&archives));
    let mut owners = FixtureChild(launch_owners(&engine, None, &[&worker]));
    let ask = "ask('work', { route: [{ instance: 'other-opencode', model: 'fixture/main' }] })";
    assert_eq!(archived_by_ask(&mut owners.0, ask, &archives), [r#"ses_Child {"archived":true}"#]);
}

/// The core has one runtime thread: it must not wait there for the reply of OpenCode.
#[test]
fn a_slow_archive_does_not_hold_up_other_calls() {
    let (arrived, archiving) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let (finished, outcome) = mpsc::channel();
    let port = answering_worker_with(move |request| {
        (request.method == "PATCH").then(|| {
            arrived.send(()).unwrap();
            finished.send(released.recv_timeout(Duration::from_secs(10)).is_ok()).unwrap();
            (204, Value::Null)
        })
    });
    let f = Fixture::new();
    let (mut owner, _) = start_opencode_owner(&f, fake_opencode::SESSION, port);
    start_ask(&mut owner.0, "ask('work')");
    archiving.recv_timeout(Duration::from_secs(20)).unwrap();
    let listed = call_opencode_fixture(&mut owner.0, "workflow_list", json!({}));
    assert!(listed["workflows"].is_array(), "{listed}");
    let _ = release.send(());
    assert!(outcome.recv().unwrap(), "the other call was answered only after the archive");
}

#[test]
fn an_opencode_session_is_archived_and_restored_by_its_own_api() {
    let archives = Archives::default();
    let seen = archives.clone();
    let port = fake_opencode::start(move |request| archive(request, &seen));
    let f = Fixture::new();
    let (mut owner, session) = start_opencode_owner(&f, fake_opencode::SESSION, port);
    let mut call = |name: &str, key: &str| {
        call_opencode_fixture(&mut owner.0, name, json!({"session_ref":session,"request_key":key}))
    };
    let archived = call("session_archive", "one");
    assert_eq!((&archived["archived"], &archived["effect"]), (&json!(true), &json!("confirmed")), "{archived}");
    assert_eq!(call("session_archive", "one"), archived);
    let restored = call("session_unarchive", "two");
    assert_eq!((&restored["archived"], &restored["effect"]), (&json!(false), &json!("confirmed")), "{restored}");
    assert_eq!(*archives.lock().unwrap(), [r#"ses_Interrupted {"archived":true}"#, r#"ses_Interrupted {"archived":false}"#]);
}

#[test]
fn project_provider_survives_a_location_change() {
    use herder::application::coordination::worker_models::{project_route, WorkerModels};
    let models: WorkerModels = serde_json::from_value(json!({
        "accounts":{"pro100":{"fixture":"p4a08eb"}},"projects":{"app":{"account":"pro100"}},
        "places":{"GPT":{"instance":ENGINE,"model":"fixture/main"}}
    })).unwrap();
    for (topic, provider) in [("app", "fixture-herder-pro100"), ("usual", "fixture")] {
        let f = Fixture::new();
        let archives = Archives::default();
        let seen = archives.clone();
        let session = Arc::new(Mutex::new(Value::Null));
        let save = session.clone();
        let port = answering_worker_observed(move |request| {
            if request.method == "PATCH" && request.body.get("location").is_some() {
                let mut current = session.lock().unwrap();
                current["location"] = request.body["location"].clone();
                return Some((200, json!({"data":*current})));
            }
            archive(request, &seen)
        }, move |body| *save.lock().unwrap() = body.clone());
        let (mut owner, _) = start_opencode_owner(&f, fake_opencode::SESSION, port);
        let route = json!(project_route(&models, topic, &["GPT".into()]));
        let ask = format!("ask('work', {{ route: {route} }})");
        archived_by_ask(&mut owner.0, &ask, &archives);
        let moved = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            reqwest::Client::new().patch(format!("http://127.0.0.1:{port}/api/session/ses_Child"))
                .json(&json!({"location":{"directory":"/worktrees/app"}})).send().await.unwrap().json::<Value>().await.unwrap()
        });
        assert_eq!(moved["data"]["location"]["directory"], "/worktrees/app");
        assert_eq!(moved["data"]["model"], json!({"providerID":provider,"id":"main"}));
    }
}
