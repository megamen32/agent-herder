use super::*;
use crate::adapters::zcode::cold_continuation::Failure;
use rusqlite::Connection;

/// Native store with one eligible, unloaded session. Each caller passes its own tempdir.
pub(crate) fn native_db(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("db.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "create table session(id,directory,workspace_id,revert,time_deleted,permission,last_outcome,time_updated);
         insert into session values('s1','/repo',null,null,null,'{\"mode\":\"build\"}',null,5);
         create table session_input(id,session_id,kind,status,status_reason,promoted_message_id,admitted_sequence,promoted_sequence,time_updated);
         create table turn_usage(session_id,turn_id,user_message_id,status,started_at,completed_at,cancelled_by_user,model_request_count,model_retry_count,tool_call_count);
         insert into turn_usage values('s1','t1','m1','completed',10,20,0,1,0,0);
         create table session_runtime_presence(session_id,owner_id,process_id);
         create table session_target(session_id,target_id,status,active_input_id,active_run_started_at,active_run_last_seen_at);
         create table model_usage(session_id,id,turn_id,status,started_at,completed_at);
         create table tool_usage(session_id,id,turn_id,status,started_at,completed_at);
         create table session_entry(session_id,type,data);
         insert into session_entry values('s1','runtime/model_selection','{\"modelSelection\":{\"providerId\":\"p\",\"modelId\":\"m\"}}');
         create table message(session_id,id,sequence,time_created,time_updated,data);
         insert into message values('s1','m1',1,1,1,'{}');
         create table part(session_id,id,message_id,sequence,time_created,time_updated,data);",
    )
    .unwrap();
    path
}

#[test]
fn persisted_native_state_yields_a_stable_eligible_proof() {
    let dir = tempfile::tempdir().unwrap();
    let path = native_db(dir.path());
    let first = preflight(&path, "s1").unwrap();
    assert_eq!(first.workspace_path, "/repo");
    assert_eq!(first.last_turn_id.as_deref(), Some("t1"));
    assert_eq!(
        first.fingerprint,
        preflight(&path, "s1").unwrap().fingerprint
    );
    assert_eq!(preflight(&path, "absent"), Err(Failure::SessionUnverified));
}

#[test]
fn missing_native_schema_is_an_unavailable_source_not_an_eligible_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    Connection::open(&path)
        .unwrap()
        .execute_batch("create table session(id,directory,workspace_id,revert,time_deleted,permission,last_outcome,time_updated);")
        .unwrap();
    assert_eq!(preflight(&path, "s1"), Err(Failure::SourceUnavailable));
    assert_eq!(
        preflight(&dir.path().join("none.sqlite"), "s1"),
        Err(Failure::SourceUnavailable)
    );
}

#[test]
fn oversized_history_is_refused_by_the_size_gate_before_content_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = native_db(dir.path());
    let oversized = "x".repeat(16 * 1024 * 1024 + 1);
    Connection::open(&path)
        .unwrap()
        .execute(
            "insert into message values('s1','m2',2,1,1,?1)",
            [oversized.as_str()],
        )
        .unwrap();
    assert_eq!(preflight(&path, "s1"), Err(Failure::SourceUnbounded));
}
