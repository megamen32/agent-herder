//! Lease, human-stop and native-store fixtures of the ZCode stdio tests: the state a Rust writer
//! needs to be admitted, and the native SQLite schema with one unloaded session.
use herder::adapters::external_registry::Backend;
use herder::application::adapter_lease::{Store, Step};
use serde_json::json;
use std::path::Path;

use super::{FREE, HELD};

pub fn store_with_held_session(path: &Path) {
    let record = |id: &str, active: bool| {
        json!({"harness":"zcode","id":id,"active":active,
            "stop":{"id":"explicit-stop:1","at":"2026-12-22T10:00:00Z","reason":"explicit-stop"},
            "ignoredStopIds":[]})
    };
    let file = json!({"version":1,"sessions":[record(HELD, true), record(FREE, false)]});
    std::fs::write(path, file.to_string()).unwrap();
}

/// A Rust-owned journal at generation 1 in the Active phase, so the Writer reaches its
/// checks and the sends are admitted. The supervisor's capability check marks Active.
pub fn rust_owned_lease(state: &Path) {
    let store = Store::new(state, "local", "zcode-official").unwrap();
    let journal = store.load().unwrap();
    let stopped = store.lifecycle(&journal, || Ok(Step::FreshReader)).unwrap();
    let started = store.start(&stopped, Backend::Rust, |_| Ok(())).unwrap();
    store
        .lifecycle(&started, || {
            Ok(Step::Checked {
                capabilities: true,
                exact_read: true,
                subscriptions: 1,
            })
        })
        .unwrap();
}

/// The native store schema of `cold_read`, with FREE as an eligible unloaded session.
pub fn native_store(path: &Path, cwd: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "create table session(id,directory,workspace_id,revert,time_deleted,permission,last_outcome,time_updated,parent_id);
         create table session_input(id,session_id,kind,status,status_reason,promoted_message_id,admitted_sequence,promoted_sequence,time_updated,payload);
         create table turn_usage(session_id,turn_id,user_message_id,status,started_at,completed_at,cancelled_by_user,model_request_count,model_retry_count,tool_call_count);
         create table session_runtime_presence(session_id,owner_id,process_id);
         create table session_target(session_id,target_id,status,active_input_id,active_run_started_at,active_run_last_seen_at);
         create table model_usage(session_id,id,turn_id,status,started_at,completed_at);
         create table tool_usage(session_id,id,turn_id,status,started_at,completed_at);
         create table session_entry(session_id,type,data);
         create table message(session_id,id,sequence,time_created,time_updated,data);
         create table part(session_id,id,message_id,sequence,time_created,time_updated,data);",
    )
    .unwrap();
    db.execute(
        "insert into session(id,directory,workspace_id,revert,time_deleted,permission,last_outcome,time_updated) values(?1,?2,null,null,null,'{\"mode\":\"build\"}',null,5)",
        [FREE, cwd.to_str().unwrap()],
    )
    .unwrap();
    db.execute(
        "insert into session_entry values(?1,'runtime/model_selection','{\"modelSelection\":{\"providerId\":\"p\",\"modelId\":\"m\"}}')",
        [FREE],
    )
    .unwrap();
}

/// The task index row the native rename leaves for a session; a draft has no native store row.
pub fn index_task(home: &Path, session: &str, dir: &Path) {
    let path = home.join(".zcode/v2/tasks-index.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "create table tasks(task_id,workspace_path,title,task_status,created_at,updated_at,model,deleted,archived);",
    )
    .unwrap();
    db.execute(
        "insert into tasks(task_id,workspace_path,title,deleted,archived) values(?1,?2,'draft',0,0)",
        rusqlite::params![session, dir.to_str().unwrap()],
    )
    .unwrap();
}

/// The rows the native server keeps for an accepted input: its session, the promoted input and
/// the user message that carries the command id.
pub fn store_input(native: &Path, session: &str, cwd: &str, envelope: &serde_json::Value) {
    store(native, session, cwd, envelope, true);
}

/// The row the native server keeps for an input it refused at once: cancelled, no message.
pub fn store_refused_input(native: &Path, session: &str, cwd: &str, envelope: &serde_json::Value) {
    store(native, session, cwd, envelope, false);
}

fn store(native: &Path, session: &str, cwd: &str, envelope: &serde_json::Value, promoted: bool) {
    let db = rusqlite::Connection::open(native).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    let command = envelope["commandId"].as_str().unwrap();
    let text = &envelope["payload"]["text"];
    let (queue, message) = (format!("queue_{command}"), format!("m-{command}"));
    // The shape ZCode 4.1.2 stores for an idle session: the text is not in `intent`, and a
    // queued send that starts at once is recorded as requested with `startNow`.
    let payload = json!({
        "intent": {"sourceCommandId": command, "clientId": "agent-herder", "kind": "sendText",
            "queueItemId": queue, "requestedDelivery": "startNow", "admittedDelivery": "startNow",
            "attachmentRefs": []},
        "conversationInputIntent": {"sourceCommandId": command, "text": text,
            "delivery": {"requested": "startNow", "admitted": "startNow"}},
        "text": text,
    });
    let data = json!({"role": "user", "anchor": {"sourceCommandId": command}});
    db.execute(
        "insert into session(id,directory,time_updated) select ?1,?2,5 where not exists(select 1 from session where id=?1)",
        [session, cwd.trim_end_matches('/')], // the native store keeps no trailing slash
    )
    .unwrap();
    if promoted {
        db.execute(
            "insert into message(session_id,id,sequence,time_created,time_updated,data) values(?1,?2,1,0,0,?3)",
            [session, &message, &data.to_string()],
        )
        .unwrap();
    }
    let status = if promoted { "promoted" } else { "cancelled" };
    db.execute(
        "insert into session_input(id,session_id,kind,status,promoted_message_id,admitted_sequence,promoted_sequence,time_updated,payload)
         values(?1,?2,'sendText',?5,?3,1,2,5,?4)",
        rusqlite::params![queue, session, promoted.then_some(message), payload.to_string(), status],
    )
    .unwrap();
}

/// A finished conversation as the native store keeps it, user and assistant in turn.
pub fn store_history(native: &Path, session: &str, texts: &[&str]) {
    let db = rusqlite::Connection::open(native).unwrap();
    for (at, text) in texts.iter().enumerate() {
        let role = if at % 2 == 0 { "user" } else { "assistant" };
        let message = format!("m{at}");
        let data = json!({"role": role, "time": {"created": 1730000000000_i64 + at as i64}});
        db.execute(
            "insert into message(session_id,id,sequence,time_created,time_updated,data) values(?1,?2,?3,0,0,?4)",
            rusqlite::params![session, message, at as i64, data.to_string()],
        )
        .unwrap();
        db.execute(
            "insert into part(session_id,id,message_id,sequence,time_created,time_updated,data) values(?1,?2,?3,0,0,0,?4)",
            rusqlite::params![session, format!("p{at}"), message, json!({"type": "text", "text": text}).to_string()],
        )
        .unwrap();
    }
}
