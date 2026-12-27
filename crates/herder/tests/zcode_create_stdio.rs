//! Create and cross-directory delivery through the real `herder_zcode_ahap` binary and the fake
//! native server. Each test has its own temporary home, its own projects and its own fake.
#[path = "support/zcode_fake.rs"]
mod zcode_fake;

use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use zcode_fake::*;

const WORK: &str = "proj-work";
const APP: &str = "proj-app";
/// The first session the fake creates in a test.
const FIRST: &str = NEW_SESSION;
const SECOND: &str = "new-session-2";

/// A fixture with two registered projects: the AHAP cwd, and `app` in another directory.
/// The `app` root is written with a trailing slash, as the native tree sometimes has it.
fn projects() -> (Fixture, PathBuf) {
    let fixture = Fixture::new();
    let app = fixture.cwd.parent().unwrap().join("app");
    std::fs::create_dir_all(&app).unwrap();
    let app_root = format!("{}/", app.display());
    let work_root = fixture.cwd.to_str().unwrap().to_owned();
    register_projects(
        &fixture.server_root(),
        &[(WORK, work_root.as_str()), (APP, app_root.as_str())],
    );
    (fixture, app)
}

fn rpc(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn create(id: u64, cwd: &Path, name: &str) -> Value {
    rpc(
        id,
        "createSession",
        json!({"options": {"name": name, "cwd": cwd.to_str().unwrap()}}),
    )
}

fn send(id: u64, session: &str, options: Value) -> Value {
    rpc(
        id,
        "sendMessage",
        json!({"id": session, "options": options}),
    )
}

fn admission(id: u64, session: &str, input: &str) -> Value {
    rpc(
        id,
        "getMessageAdmission",
        json!({"id": session, "inputId": input}),
    )
}

/// Moves a native session to another directory, as the native store records it.
fn move_session(fixture: &Fixture, session: &str, dir: &Path) {
    let db = rusqlite::Connection::open(fixture.native_db()).unwrap();
    db.execute(
        "update session set directory=?1 where id=?2",
        params![dir.to_str().unwrap(), session],
    )
    .unwrap();
}

/// The native rows of one queued send that `lookup` reads: the session input and its promoted
/// user message, in `dir`. The journal key of the send is `input` with this text.
fn seed_queue_admission(fixture: &Fixture, session: &str, input: &str, text: &str) {
    let db = rusqlite::Connection::open(fixture.native_db()).unwrap();
    let payload = json!({
        "intent": {"sourceCommandId": input, "clientId": "agent-herder", "kind": "sendText",
            "queueItemId": format!("queue_{input}"), "requestedDelivery": "startNow"},
        "conversationInputIntent": {"sourceCommandId": input, "text": text},
        "text": text,
    });
    let message = format!("m-queue_{input}");
    db.execute(
        "insert into session_input(id,session_id,kind,status,status_reason,promoted_message_id,admitted_sequence,promoted_sequence,time_updated,payload)
         values(?1,?2,'sendText','promoted',null,?3,1,2,5,?4)",
        params![format!("queue_{input}"), session, message, payload.to_string()],
    )
    .unwrap();
    db.execute(
        "insert into message(session_id,id,sequence,time_created,time_updated,data) values(?1,?2,1,0,0,?3)",
        params![
            session,
            message,
            json!({"role": "user", "anchor": {"sourceCommandId": input}}).to_string()
        ],
    )
    .unwrap();
}

fn assert_not_submitted(reply: &Value) {
    let data = &reply["error"]["data"];
    assert_eq!(reply["error"]["code"], -32000, "{reply}");
    assert_eq!(data["outcome"], "not_submitted", "{reply}");
    assert_eq!(data["admitted"], false, "{reply}");
    assert_eq!(data["notSubmitted"], true, "{reply}");
    assert_eq!(data["retryable"], false, "{reply}");
    assert!(
        data["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "{reply}"
    );
}

#[test]
fn the_fake_names_a_directory_by_its_registered_root() {
    let tree = json!({"projects": [{"roots": [{"rootPath": "/w/"}]}, {"roots": [{"rootPath": "/x"}]}]});
    for (cwd, root) in [("/w", Some("/w/")), ("/w/", Some("/w/")), ("/x/", Some("/x")), ("/w/sub", None)] {
        assert_eq!(registered_root(&tree, cwd).as_deref(), root, "{cwd}");
    }
    assert_eq!(registered_root(&json!({}), "/w"), None);
}

#[test]
fn create_in_another_project_uses_its_project_id_and_is_renamed() {
    let (fixture, app) = projects();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let (_, replies) = run_writer(&fixture, &[create(10, &app, "app task")]);
    assert_eq!(replies[0]["result"]["id"], FIRST, "{}", replies[0]);
    assert_eq!(
        replies[0]["result"]["cwd"],
        app.to_str().unwrap(),
        "{}",
        replies[0]
    );
    let created = fake.created();
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(created[0]["projectId"], APP, "{created:?}");
    // ZCode compares the path with its registered root literally; the identity has no slash.
    assert_eq!(created[0]["workspacePath"], format!("{}/", app.display()), "{created:?}");
    assert_eq!(created[0]["workspaceIdentity"], app.to_str().unwrap(), "{created:?}");
    let renames = fake.renames();
    assert_eq!(renames.len(), 1, "{renames:?}");
    assert_eq!(renames[0]["taskId"], FIRST, "{renames:?}");
    assert_eq!(renames[0]["title"], "app task", "{renames:?}");
}

#[test]
fn first_send_into_a_new_draft_and_a_queue_send_into_another_directory_reach_native() {
    let (fixture, app) = projects();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    move_session(&fixture, FREE, &app);
    let requests = [
        create(10, &app, "draft"),
        send(11, FIRST, json!({"queue": true, "inputId": "d1", "message": "first"})),
        send(
            12,
            FREE,
            json!({"queue": true, "inputId": "q1", "message": "elsewhere"}),
        ),
    ];
    let (_, replies) = run_writer(&fixture, &requests);
    assert_eq!(replies[0]["result"]["id"], FIRST, "{}", replies[0]);
    assert_eq!(replies[1]["result"]["ok"], true, "{}", replies[1]);
    assert_eq!(replies[2]["result"]["ok"], true, "{}", replies[2]);
    let sessions: Vec<String> = fake
        .sent()
        .iter()
        .map(|e| e["sessionId"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        sessions,
        vec![FIRST.to_owned(), FREE.to_owned()],
        "{:?}",
        fake.sent()
    );
}

/// A definitive first-input refusal leaves the new session empty. A separate input should
/// reach the same native draft, rather than being refused as a loaded session without history.
#[test]
fn a_refused_first_input_does_not_block_the_next_input_into_the_owned_draft() {
    let (fixture, _) = projects();
    let fake = Fake::spawn(
        &fixture.server_root(),
        Scenario { refuse_first_send: true, ..Scenario::default() },
    );
    let requests = [
        create(10, &fixture.cwd, "draft"),
        send(11, FIRST, json!({"queue": true, "inputId": "d1", "message": "first"})),
        send(12, FIRST, json!({"queue": true, "inputId": "d2", "message": "second"})),
    ];
    let (_, replies) = run_writer(&fixture, &requests);
    assert_eq!(replies[0]["result"]["id"], FIRST, "{}", replies[0]);
    assert_eq!(replies[1]["error"]["code"], -32000, "{}", replies[1]);
    assert!(replies[1]["error"]["data"]["reason"].as_str().unwrap().contains("modelUnavailable"));
    assert_eq!(fake.creates(), 1);
    assert_eq!(replies[2]["result"]["ok"], true, "{}", replies[2]);
    let sent = fake.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["sessionId"], FIRST);
    assert_eq!(sent[1]["sessionId"], FIRST);
    assert_ne!(sent[0]["commandId"], sent[1]["commandId"]);
    assert!(fixture.journal().pending.is_none());
}

#[test]
fn a_refused_first_input_is_not_sent_again() {
    let (fixture, _) = projects();
    let fake = Fake::spawn(&fixture.server_root(), Scenario { refuse_first_send: true, ..Scenario::default() });
    let first = json!({"queue":true,"inputId":"d1","message":"first"});
    let (_, replies) = run_writer(&fixture, &[
        create(10, &fixture.cwd, "draft"), send(11, FIRST, first.clone()), send(12, FIRST, first),
    ]);
    assert_eq!(replies[0]["result"]["id"], FIRST);
    assert_eq!(replies[1]["error"]["code"], -32000);
    assert_eq!(replies[2]["error"]["code"], -32000, "{}", replies[2]);
    assert_eq!(fake.sends(), 1);
    assert!(fixture.journal().pending.is_none());
}

#[test]
fn an_uncertain_refusal_or_failed_detach_or_changed_proof_never_restores_the_draft() {
    let refused = |ack, missing| Scenario {
        refuse_first_send: true,
        refusal_ack: Some(ack),
        omit_refused_input: missing,
        ..Scenario::default()
    };
    for (scenario, first_code, pending) in [
        (refused(r#"{"status":"rejected"}"#, true), -32000, false),
        (refused(r#"{"status":"rejected","sessionId":"other"}"#, false), -32000, false),
        (refused(r#"{"inputId":"other"}"#, false), -32000, false),
        (refused(r#"{"commandId":"other"}"#, false), -32001, true),
        (Scenario { refuse_first_send: true, omit_refused_input: true, ..Scenario::default() }, -32001, true),
        (Scenario { drop_on_send: true, ..Scenario::default() }, -32001, true),
        (Scenario { refuse_first_send: true, refuse_unsubscribe: true, ..Scenario::default() }, -32000, false),
        (Scenario { refuse_first_send: true, changed_draft_trace: true, ..Scenario::default() }, -32000, false),
    ] {
        let (fixture, _) = projects();
        let fake = Fake::spawn(&fixture.server_root(), scenario);
        let (_, replies) = run_writer(&fixture, &[
            create(10, &fixture.cwd, "draft"),
            send(11, FIRST, json!({"queue":true,"inputId":"d1","message":"first"})),
            send(12, FIRST, json!({"queue":true,"inputId":"d2","message":"second"})),
        ]);
        assert_eq!(replies[0]["result"]["id"], FIRST, "{}", replies[0]);
        assert_eq!(replies[1]["error"]["code"], first_code, "{}", replies[1]);
        assert!(replies[2].get("error").is_some(), "{}", replies[2]);
        assert_eq!(fake.sends(), 1, "no second native command");
        assert_eq!(fixture.journal().pending.is_some(), pending);
    }
}

#[test]
fn an_accepted_first_input_consumes_the_draft_and_the_next_uses_loaded_history() {
    let (fixture, _) = projects();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let (_, replies) = run_writer(&fixture, &[
        create(10, &fixture.cwd, "draft"),
        send(11, FIRST, json!({"queue":true,"inputId":"d1","message":"first"})),
        send(12, FIRST, json!({"queue":true,"inputId":"d2","message":"second"})),
    ]);
    assert_eq!(replies[0]["result"]["id"], FIRST);
    assert_eq!(replies[1]["result"]["ok"], true, "{}", replies[1]);
    assert_eq!(replies[2]["result"]["ok"], true, "{}", replies[2]);
    assert_eq!(fake.sends(), 2);
    assert!(fixture.journal().pending.is_none());
}

/// The owner reads this state before the first send and refuses an unobserved session.
#[test]
fn a_new_draft_without_a_native_row_is_observed_as_loaded_and_idle() {
    let (fixture, app) = projects();
    let _fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    index_task(&fixture.home, FIRST, &app.join("")); // the index repeats the registered root
    let (_, replies) = run_writer(
        &fixture,
        &[
            create(10, &app, "draft"),
            rpc(11, "getQueuedContinuationState", json!({"id": FIRST})),
        ],
    );
    assert_eq!(replies[0]["result"]["id"], FIRST, "{}", replies[0]);
    let state = &replies[1]["result"];
    assert_eq!(state["status"], "idle", "{state}");
    assert_eq!(state["meta"]["nativeLoaded"], true, "{state}");
    assert_ne!(state["meta"]["nativeStateObserved"], false, "{state}");
}

/// After the first turn the task index says `completed`; the loaded runtime still takes input.
#[test]
fn a_loaded_session_with_a_finished_turn_is_idle_for_the_queue() {
    let (fixture, app) = projects();
    let _fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    index_task(&fixture.home, FREE, &app.join(""));
    rusqlite::Connection::open(fixture.home.join(".zcode/v2/tasks-index.sqlite"))
        .unwrap()
        .execute("update tasks set task_status='completed'", [])
        .unwrap();
    let (_, replies) = run_writer(
        &fixture,
        &[rpc(11, "getQueuedContinuationState", json!({"id": FREE}))],
    );
    let state = &replies[0]["result"];
    assert_eq!(state["status"], "idle", "{}", replies[0]);
    assert_eq!(state["meta"]["nativeLoaded"], true, "{state}");
}

#[test]
fn admission_is_found_for_a_send_into_another_directory() {
    let (fixture, app) = projects();
    let _fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    move_session(&fixture, FREE, &app);
    seed_queue_admission(&fixture, FREE, "q9", "hello");
    let requests = [
        send(
            10,
            FREE,
            json!({"queue": true, "inputId": "q9", "message": "hello", "origin": "human"}),
        ),
        admission(11, FREE, "q9"),
    ];
    let (_, replies) = run_writer(&fixture, &requests);
    assert_eq!(replies[0]["result"]["ok"], true, "{}", replies[0]);
    assert_eq!(replies[1]["result"]["state"], "admitted", "{}", replies[1]);
    assert_eq!(
        replies[1]["result"]["receipt"]["inputId"], "q9",
        "{}",
        replies[1]
    );
}

#[test]
fn unregistered_directory_is_not_submitted_with_its_reason_and_the_next_create_works() {
    let (fixture, app) = projects();
    let loose = fixture.cwd.parent().unwrap().join("loose");
    std::fs::create_dir_all(&loose).unwrap();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let (_, replies) = run_writer(
        &fixture,
        &[
            create(10, &loose, "loose task"),
            create(11, &app, "app task"),
        ],
    );
    assert_not_submitted(&replies[0]);
    let reason = replies[0]["error"]["data"]["reason"].as_str().unwrap();
    assert!(reason.contains(loose.to_str().unwrap()), "{reason}");
    assert!(reason.contains("ZCode"), "{reason}");
    assert_eq!(replies[1]["result"]["id"], FIRST, "{}", replies[1]);
    assert_eq!(
        fake.creates(),
        1,
        "a refused directory must not reach createSession"
    );
}

#[test]
fn server_refused_create_is_not_submitted_and_the_next_create_works() {
    let (fixture, app) = projects();
    let scenario = Scenario {
        refuse_first_create: true,
        ..Scenario::default()
    };
    let _fake = Fake::spawn(&fixture.server_root(), scenario);
    let (_, replies) = run_writer(
        &fixture,
        &[create(10, &app, "refused"), create(11, &app, "retry")],
    );
    assert_not_submitted(&replies[0]);
    assert!(
        replies[0]["error"]["data"]["reason"]
            .as_str()
            .unwrap()
            .contains("fixture create refused"),
        "{}",
        replies[0]
    );
    assert_eq!(replies[1]["result"]["id"], FIRST, "{}", replies[1]);
}

#[test]
fn lost_create_is_unknown_and_the_next_create_and_send_work() {
    let (fixture, app) = projects();
    let scenario = Scenario {
        drop_first_create: true,
        ..Scenario::default()
    };
    let fake = Fake::spawn(&fixture.server_root(), scenario);
    let requests = [
        create(10, &app, "lost"),
        create(11, &app, "after"),
        send(
            12,
            FIRST,
            json!({"queue": true, "inputId": "d2", "message": "after loss"}),
        ),
    ];
    let (_, replies) = run_writer(&fixture, &requests);
    assert_eq!(replies[0]["error"]["code"], -32001, "{}", replies[0]);
    assert_eq!(replies[1]["result"]["id"], FIRST, "{}", replies[1]);
    assert_eq!(replies[2]["result"]["ok"], true, "{}", replies[2]);
    assert_eq!(fake.sends(), 1);
}

#[test]
fn two_sessions_with_one_name_are_both_created_with_distinct_traces() {
    let (fixture, app) = projects();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let (_, replies) = run_writer(
        &fixture,
        &[create(10, &app, "same"), create(11, &app, "same")],
    );
    assert_eq!(replies[0]["result"]["id"], FIRST, "{}", replies[0]);
    assert_eq!(replies[1]["result"]["id"], SECOND, "{}", replies[1]);
    let traces: Vec<Value> = fake
        .created()
        .iter()
        .map(|a| a["sessionTraceId"].clone())
        .collect();
    assert_eq!(traces.len(), 2, "{traces:?}");
    assert_ne!(
        traces[0], traces[1],
        "two creates share one trace: {traces:?}"
    );
}

#[test]
fn a_send_after_the_draft_was_taken_keeps_the_draft_directory() {
    let (fixture, app) = projects();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let requests = [
        create(10, &app, "draft"),
        send(11, FIRST, json!({"queue": true, "inputId": "d1", "message": "first"})),
        send(12, FIRST, json!({"queue": true, "inputId": "d2", "message": "second"})),
    ];
    let (_, replies) = run_writer(&fixture, &requests);
    assert_eq!(replies[1]["result"]["ok"], true, "{}", replies[1]);
    assert_eq!(replies[2]["result"]["ok"], true, "{}", replies[2]);
    assert_eq!(fake.sends(), 2);
}

/// 32 sessions wait for their first message. A create the server refuses takes no place, so the oldest of them still
/// gets its message; a create that succeeds takes the place of the oldest one.
#[test]
fn a_refused_create_leaves_every_waiting_draft_usable() {
    for (refused, first_accepted) in [(true, true), (false, false)] {
        let (fixture, _) = projects();
        let scenario = Scenario { refuse_create_at: refused.then_some(33), ..Scenario::default() };
        let fake = Fake::spawn(&fixture.server_root(), scenario);
        let mut calls: Vec<Value> = (1..=33).map(|n| create(n, &fixture.cwd, &format!("task {n}"))).collect();
        calls.push(send(34, FIRST, json!({"inputId": "first", "message": "hi", "queue": true, "origin": "automation"})));
        let (_, replies) = run_writer(&fixture, &calls);
        assert_eq!(replies[32]["error"].is_null(), !refused, "{}", replies[32]);
        assert_eq!(replies[33]["result"]["ok"] == true, first_accepted, "refused={refused}: {}", replies[33]);
        assert_eq!(fake.sends(), usize::from(first_accepted));
    }
}
