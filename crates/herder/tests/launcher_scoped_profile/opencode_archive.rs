use super::{fake_opencode::Request, *};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

type Archives = Arc<Mutex<Vec<String>>>;

/// OpenCode 2.6.7: 204 without a body, also when the session is in that state already.
fn archive(request: &Request, archives: &Archives) -> Option<fake_opencode::Reply> {
    (request.method == "PATCH").then(|| {
        let id = request.target.rsplit('/').next().unwrap_or_default();
        archives.lock().unwrap().push(format!("{id} {}", request.body));
        (204, Value::Null)
    })
}

/// A finished OpenCode session keeps its prompt cache warm for an hour and pays
/// for it; an archived one does not.
#[test]
fn a_worker_is_archived_once_after_its_answer() {
    let archives = Archives::default();
    let seen = archives.clone();
    let mut messages = json!([]);
    let port = fake_opencode::start(move |request| match (request.method.as_str(), request.target.as_str()) {
        ("POST", "/api/session") => Some((200, json!({"data":{"id":"ses_Child"}}))),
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
        _ => archive(request, &seen),
    });
    let f = Fixture::new();
    let (mut owner, _) = start_opencode_owner(&f, fake_opencode::SESSION, port);
    let mut call = |name: &str, args| call_opencode_fixture(&mut owner.0, name, args);
    let source = "export default async function main() { return await ask('work'); }";
    call("workflow_save", json!({"name":"one-ask","source":source,"triggers":[]}));
    let started = call("workflow_run", json!({"name":"one-ask","args":"{}"}));
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut run = Value::Null;
    while Instant::now() < deadline && (run["state"] != "completed" || archives.lock().unwrap().is_empty()) {
        thread::sleep(Duration::from_millis(100));
        run = call("workflow_status", json!({"run_id":started["run_id"]}))["run"].clone();
    }
    assert_eq!(run["result"], "child answer", "{run}");
    assert_eq!(*archives.lock().unwrap(), [r#"ses_Child {"archived":true}"#]);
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
