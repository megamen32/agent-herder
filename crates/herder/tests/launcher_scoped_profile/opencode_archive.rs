use super::{fake_opencode::Request, *};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const ENGINE: &str = "native-opencode";

#[test]
fn delivery_restores_only_archived_sessions_and_survives_a_failed_restore() {
    for (archived, status) in [(true, 204), (false, 204), (true, 500)] {
        let writes = Archives::default();
        let seen = writes.clone();
        let port = fake_opencode::start(
            move |request| match (request.method.as_str(), request.target.as_str()) {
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
                    Some((
                        200,
                        json!({"data":{"id":"msg_Followup",
                        "sessionID":fake_opencode::SESSION,"delivery":"queue"}}),
                    ))
                }
                _ => None,
            },
        );
        let f = Fixture::new();
        let (mut owner, session) = start_opencode_owner(&f, fake_opencode::SESSION, port);
        let reply = call_opencode_fixture(
            &mut owner.0,
            "deliver_message",
            json!({
                "session_ref":session,"request_key":"follow-up","mode":"queue","message":"continue"
            }),
        );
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
    fake_opencode::start(
        move |request| match (request.method.as_str(), request.target.as_str()) {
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
                Some((
                    200,
                    json!({"data":{"id":"msg_Prompt","sessionID":"ses_Child","delivery":"queue"}}),
                ))
            }
            ("GET", target) if target.starts_with("/api/session/ses_Child/message") => {
                Some((200, json!({"data":messages})))
            }
            _ => other(request),
        },
    )
}

/// Starts one `ask` on the first owner.
fn start_ask(owner: &mut std::process::Child, ask: &str) -> Value {
    let source = format!("export default async function main() {{ return await {ask}; }}");
    let saved = call_opencode_fixture(
        owner,
        "workflow_save",
        json!({"name":"one-ask","source":source,"triggers":[],"instance_ref":ENGINE}),
    );
    assert_eq!(saved["workflow"]["revision"], 1, "{saved}");
    call_opencode_fixture(
        owner,
        "workflow_run",
        json!({"name":"one-ask","args":"{}","instance_ref":ENGINE}),
    )
}

/// Runs one `ask` and returns what was archived.
fn archived_by_ask(owner: &mut std::process::Child, ask: &str, archives: &Archives) -> Vec<String> {
    let started = start_ask(owner, ask);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut run = Value::Null;
    while Instant::now() < deadline && run["state"] != "completed" {
        thread::sleep(Duration::from_millis(100));
        let read = json!({"run_id":started["run_id"],"instance_ref":ENGINE});
        run = call_opencode_fixture(owner, "workflow_status", read)["run"].clone();
    }
    assert_eq!(run["result"], "child answer", "{started} {run}");
    archives.lock().unwrap().clone()
}

#[test]
fn absent_setting_keeps_the_answer_visible() {
    let archives = Archives::default();
    let f = Fixture::new();
    let (mut owner, _) = start_opencode_owner(&f, fake_opencode::SESSION, answering_worker(&archives));
    assert!(archived_by_ask(&mut owner.0, "ask('work')", &archives).is_empty());
    thread::sleep(Duration::from_secs(3));
    assert!(archives.lock().unwrap().is_empty());
}

#[test]
fn another_instance_also_keeps_the_answer_by_default() {
    let archives = Archives::default();
    let (engine, worker) = (Fixture::new(), Fixture::new());
    write_opencode_profile(
        &engine,
        "native-opencode",
        fake_opencode::SESSION,
        fake_opencode::start(|_| None),
    );
    write_opencode_profile(
        &worker,
        "other-opencode",
        fake_opencode::SESSION,
        answering_worker(&archives),
    );
    let mut owners = FixtureChild(launch_owners(&engine, None, &[&worker]));
    let ask = "ask('work', { route: [{ instance: 'other-opencode', model: 'fixture/main' }] })";
    assert!(archived_by_ask(&mut owners.0, ask, &archives).is_empty());
}

#[test]
fn a_closed_quiet_child_can_be_repaired_and_archived_again() {
    archive_scenario(false, false, false);
}

#[test]
fn incomplete_registry_archives_only_the_listed_child_after_a_lost_answer() {
    archive_scenario(true, false, false);
}

#[test]
fn a_later_owner_message_keeps_the_child_visible() {
    archive_scenario(false, true, false);
}

#[test]
fn a_reopened_item_is_rechecked_after_the_last_history_page() {
    archive_scenario(true, false, true);
}

fn archive_scenario(lost: bool, mine: bool, reopen: bool) {
    let f = Fixture::new();
    fs::create_dir_all(f.root.join("channels")).unwrap();
    fs::write(
        f.root.join("channels/worker-models.json"),
        r#"{"archiveAfterMinutes":1}"#,
    )
    .unwrap();
    let archives = Archives::default();
    let seen = archives.clone();
    let phase = Arc::new(Mutex::new("new"));
    let current = phase.clone();
    let mut created = false;
    let mut sent = false;
    let mut archived = false;
    let mut repaired = false;
    let mut prompted = 0;
    let lists = Arc::new(Mutex::new(0));
    let observed = lists.clone();
    let reached_end = Arc::new(Mutex::new(false));
    let last_page = reached_end.clone();
    let plan = f.root.join("channels/topics/plan.jsonl");
    let (rechecked_tx, rechecked_rx) = std::sync::mpsc::channel();
    let (archive_tx, archive_rx) = std::sync::mpsc::channel();
    let port = fake_opencode::start(move |request| {
        let mode = *current.lock().unwrap();
        if mode == "active" && request.method == "GET" && request.target.split('?').next() == Some("/api/session") {
            *observed.lock().unwrap() += 1;
        }
        let at = if mode == "new" {
            prompted
        } else if repaired {
            5000
        } else {
            2000
        };
        let mut child = fake_opencode::session("ses_Child");
        child["time"]["updated"] = json!(at + 2);
        if archived {
            child["time"]["archived"] = json!(at + 3);
        }
        if mode == "busy" {
            child["time"]["busy"] = json!(at);
        }
        match (request.method.as_str(), request.target.split('?').next().unwrap()) {
            ("POST", "/api/session") => {
                let id = if lost && created { "ses_Missing" } else { "ses_Child" };
                created = true;
                Some((200, json!({"data":{"id":id}})))
            }
            ("POST", "/api/session/ses_Missing/prompt") => Some((
                200,
                json!({"data":{"id":"msg_Missing","sessionID":"ses_Missing","delivery":"queue"}}),
            )),
            ("POST", "/api/session/ses_Child/prompt") => {
                prompted = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
                repaired = sent;
                sent = true;
                let id = if repaired { "msg_Repair" } else { "msg_Prompt" };
                Some((
                    200,
                    json!({"data":{"id":id,"sessionID":"ses_Child","delivery":"queue"}}),
                ))
            }
            ("GET", "/api/session") if lost && mode != "new" => {
                Some((200, json!({"data":[child],"cursor":{"next":null}})))
            }
            ("GET", "/api/session") if sent => Some((
                200,
                json!({"data":[child, fake_opencode::session(fake_opencode::SESSION)],"cursor":{"next":null}}),
            )),
            ("GET", "/api/session/active") if mode == "busy" => {
                Some((200, json!({"data":{"ses_Child":{"type":"busy"}}})))
            }
            ("GET", "/api/session/ses_Child") if sent => {
                if reopen && *last_page.lock().unwrap() {
                    let _ = rechecked_tx.send(());
                }
                Some((200, json!({"data":child})))
            }
            ("GET", "/api/session/ses_Child/message") if sent => {
                if matches!(mode, "quiet" | "mine") && (!lost || reopen) && !repaired {
                    // Force native pagination when the stable export is unavailable.
                    if request.target.contains("limit=200") {
                        return Some((500, json!({})));
                    }
                    let page = request
                        .target
                        .split_once("cursor=p")
                        .and_then(|(_, n)| n.split('&').next()?.parse::<u64>().ok())
                        .unwrap_or(0);
                    if page < 11 {
                        let rows: Vec<_> = (0..30).map(|i| {
                            let n = 330 - page * 30 - i;
                            json!({"type":"assistant","id":format!("msg_Long{n}"),"content":[{"type":"text","text":"work"}],"finish":"stop","time":{"created":at+n+2,"completed":at+n+2}})
                        }).collect();
                        return Some((200, json!({"data":rows,"cursor":{"next":format!("p{}",page+1)}})));
                    }
                    let mut reached = last_page.lock().unwrap();
                    if reopen && !*reached {
                        // A different coordination writer reopens the item before
                        // the final history page is returned. No chat activity changes.
                        use std::io::Write as _;
                        fs::OpenOptions::new()
                            .append(true)
                            .open(&plan)
                            .unwrap()
                            .write_all(b"{\"type\":\"task\",\"id\":\"one\",\"from\":\"lead\",\"state\":\"blocked\"}\n")
                            .unwrap();
                    }
                    *reached = true;
                }
                let mut rows = vec![json!({"type":"user","id":"msg_Prompt","text":"work","time":{"created":at}})];
                if !lost {
                    rows.insert(0, json!({"type":"assistant","id":"msg_Answer","content":[{"type":"text","text":"child answer"}],"finish":"stop","time":{"created":at+1,"completed":at+1}}));
                }
                if repaired || mode == "mine" {
                    let id = if repaired { "msg_Repair" } else { "msg_Mine" };
                    rows.insert(
                        0,
                        json!({"type":"user","id":id,"text":"continue","time":{"created":at+2}}),
                    );
                }
                Some((200, json!({"data":rows})))
            }
            ("PATCH", _) => {
                archived = request.body["archived"] == true;
                if reopen && archived {
                    let _ = archive_tx.send(());
                }
                archive(request, &seen)
            }
            _ => None,
        }
    });
    let (mut owner, _) = start_opencode_owner(&f, fake_opencode::SESSION, port);
    let task = json!({"me":"lead","topic":"plan","id":"one","text":"work","state":"active"});
    call_opencode_fixture(&mut owner.0, "goal_set", task);
    let ask = r#"ask('one: you do this one item of the shared list "plan".\n\nwork')"#;
    if lost {
        start_ask(&mut owner.0, &format!("Promise.all([{ask}, {ask}])"));
    } else {
        assert!(archived_by_ask(&mut owner.0, ask, &archives).is_empty());
    }
    // A blocked item may hold a question about its chat: nothing is even listed.
    let blocked = json!({"me":"lead","topic":"plan","id":"one","state":"blocked","note":"a question"});
    call_opencode_fixture(&mut owner.0, "goal_set", blocked);
    *phase.lock().unwrap() = "active";
    thread::sleep(Duration::from_secs(12));
    assert_eq!(*lists.lock().unwrap(), 0, "no archive list for a blocked item");
    assert!(archives.lock().unwrap().is_empty());
    *phase.lock().unwrap() = "busy";
    let closed = call_opencode_fixture(
        &mut owner.0,
        "goal_set",
        json!({"me":"lead","topic":"plan","id":"one","state":"done","note":"finished"}),
    );
    thread::sleep(Duration::from_secs(12));
    assert!(archives.lock().unwrap().is_empty(), "{closed}");
    if mine {
        *phase.lock().unwrap() = "mine";
        thread::sleep(Duration::from_secs(12));
        assert!(*reached_end.lock().unwrap(), "owner input on the last page was read");
        assert!(archives.lock().unwrap().is_empty());
        return;
    }
    *phase.lock().unwrap() = "quiet";
    if reopen {
        // Wait for the fresh status read after the synchronous last-page edit,
        // then observe whether the archive edge is incorrectly invoked.
        rechecked_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(*reached_end.lock().unwrap());
        use herder::application::coordination::{channel::GoalState, channel_store::ChannelStore};
        let store = ChannelStore::new(f.root.join("channels"));
        let channel = store.read(&store.topic_path("plan").unwrap()).unwrap();
        assert_eq!(channel.tasks["one"].goal.state, GoalState::Blocked);
        assert!(
            archive_rx.recv_timeout(Duration::from_secs(5)).is_err(),
            "a chat whose hand-out item reopened during history must stay open"
        );
        assert!(archives.lock().unwrap().is_empty());
        return;
    }
    if lost {
        let listed = call_opencode_fixture(&mut owner.0, "session_list", json!({"instance_ref":ENGINE}));
        assert_eq!(listed["native_coverage_complete"], false, "{listed}");
        assert!(
            listed["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["id"] == "ses_Missing" && s["status"] == "unknown"),
            "{listed}"
        );
    }
    let wait = |count| {
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline && archives.lock().unwrap().len() < count {
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(archives.lock().unwrap().len(), count, "{closed}");
    };
    wait(1);
    assert_eq!(archives.lock().unwrap()[0], r#"ses_Child {"archived":true}"#);
    if !lost {
        assert!(*reached_end.lock().unwrap(), "archive checked all twelve pages");
        let listed = call_opencode_fixture(&mut owner.0, "session_list", json!({"instance_ref":ENGINE}));
        let session = listed["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == "ses_Child")
            .unwrap();
        call_opencode_fixture(
            &mut owner.0,
            "deliver_message",
            json!({"session_ref":session["session_ref"],"request_key":"repair","mode":"queue","message":"continue"}),
        );
        wait(3);
        assert_eq!(
            &archives.lock().unwrap()[1..],
            &[r#"ses_Child {"archived":false}"#, r#"ses_Child {"archived":true}"#]
        );
    }
}

/// Server-100, 29.12: a worker whose turn failed, and one whose item went on with a repair
/// in a new chat, stayed in the owner's list for days.
#[test]
fn an_ended_chat_of_an_item_that_goes_on_is_archived_also_after_an_error() {
    for failed in [false, true] {
        let f = Fixture::new();
        fs::create_dir_all(f.root.join("channels")).unwrap();
        fs::write(f.root.join("channels/worker-models.json"), r#"{"archiveAfterMinutes":1}"#).unwrap();
        let archives = Archives::default();
        let seen = archives.clone();
        let quiet = Arc::new(Mutex::new(false));
        let ended = quiet.clone();
        let mut sent = None;
        let port = fake_opencode::start(move |request| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
            // The answer comes now; for the archive the same chat is long quiet.
            let at = if *ended.lock().unwrap() { 2000 } else { sent.unwrap_or(now) };
            let mut child = fake_opencode::session("ses_Child");
            child["time"]["updated"] = json!(at + 2);
            if failed && *ended.lock().unwrap() {
                child["outcome"] = json!("failed");
            }
            match (request.method.as_str(), request.target.split('?').next().unwrap()) {
                ("POST", "/api/session") => Some((200, json!({"data":{"id":"ses_Child"}}))),
                ("POST", "/api/session/ses_Child/prompt") => {
                    sent = Some(now);
                    Some((200, json!({"data":{"id":"msg_Prompt","sessionID":"ses_Child","delivery":"queue"}})))
                }
                ("GET", "/api/session") => Some((200, json!({"data":[child],"cursor":{"next":null}}))),
                ("GET", "/api/session/ses_Child") => Some((200, json!({"data":child}))),
                ("GET", "/api/session/ses_Child/message") if sent.is_some() => Some((200, json!({"data":[
                    {"type":"assistant","id":"msg_Answer","content":[{"type":"text","text":"child answer"}],
                     "finish":"stop","time":{"created":at + 1,"completed":at + 1}},
                    {"type":"user","id":"msg_Prompt","text":"work","time":{"created":at}}]}))),
                _ => archive(request, &seen),
            }
        });
        let (mut owner, _) = start_opencode_owner(&f, fake_opencode::SESSION, port);
        call_opencode_fixture(&mut owner.0, "goal_set", json!({"me":"lead","topic":"plan","id":"one","text":"work","state":"active"}));
        let ask = r#"ask('one: you do this one item of the shared list "plan".\n\nwork')"#;
        assert!(archived_by_ask(&mut owner.0, ask, &archives).is_empty());
        *quiet.lock().unwrap() = true;
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline && archives.lock().unwrap().is_empty() {
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(*archives.lock().unwrap(), [r#"ses_Child {"archived":true}"#], "failed={failed}");
    }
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
    assert_eq!(
        (&archived["archived"], &archived["effect"]),
        (&json!(true), &json!("confirmed")),
        "{archived}"
    );
    assert_eq!(call("session_archive", "one"), archived);
    let restored = call("session_unarchive", "two");
    assert_eq!(
        (&restored["archived"], &restored["effect"]),
        (&json!(false), &json!("confirmed")),
        "{restored}"
    );
    assert_eq!(
        *archives.lock().unwrap(),
        [
            r#"ses_Interrupted {"archived":true}"#,
            r#"ses_Interrupted {"archived":false}"#
        ]
    );
}

#[test]
fn project_account_survives_a_location_change() {
    use herder::application::coordination::worker_models::{project_route, WorkerModels};
    let models: WorkerModels = serde_json::from_value(json!({
        "accounts":{"pro100":{"fixture":"p4a08eb"}},"accountPlaces":{"gpt/usual":[format!("{ENGINE}/fixture")]},
        "projects":{"app":{"onlyAccounts":["gpt/pro100"]}},
        "places":{"GPT":{"instance":ENGINE,"model":"fixture/main"}}
    })).unwrap();
    for (topic, id) in [("app", "pro100/main"), ("usual", "main")] {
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
        assert_eq!(moved["data"]["model"], json!({"providerID":"fixture","id":id}));
    }
}
