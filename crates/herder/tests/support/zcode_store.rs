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

