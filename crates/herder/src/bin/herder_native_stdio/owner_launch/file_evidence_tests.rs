use super::{build, OpenedOwner, RecoveryRunner, ScopedAuthority, Writer};
use herder::application::{
    scoped_stop::mcp_read::FILE_EDITOR_MESSAGE_CURSOR, target_gate::acquire_pinned,
};
use herder::mcp::catalog::{Access, Dispatched, Request, Session};
use rusqlite::{functions::FunctionFlags, Connection};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};

#[tokio::test]
async fn panel_file_evidence_cursor_returns_native_edit_receipt_through_shared_read() {
    let temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let home = temp.path();
    let database = home.join("owner.db");
    let gate = home.join("gate");
    drop(Writer::create_file(&database).unwrap());
    let store = Connection::open(&database).unwrap();
    store
        .create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            |_| Ok(1),
        )
        .unwrap();
    store
        .execute_batch(include_str!("../../../store/migration_v1_v2.sql"))
        .unwrap();
    store
        .execute_batch(include_str!("../../../store/migration_v2_v3.sql"))
        .unwrap();
    drop(store);
    let meta = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&gate)
        .unwrap()
        .metadata()
        .unwrap();
    let guard = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
    assert!(Writer::open_file(&database)
        .unwrap()
        .initialize_fresh_stop_authority(&guard, "generation", "now")
        .unwrap());
    drop(guard);

    let fake = home.join("fake-codex");
    fs::write(
        &fake,
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/launcher_scoped_profile/recovery_fake_codex.py"
        )),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let profile = serde_json::from_value(json!({
        "principal":"local-owner","node":"local","instance":"codex-test",
        "executable":fake,"code_home":home,"cwd":home
    }))
    .unwrap();
    let authority =
        ScopedAuthority::new(database.clone(), gate.clone(), "generation".into()).unwrap();
    let opened = OpenedOwner::new(authority, profile, database, gate, "generation".into());
    let owner = build::build(opened, RecoveryRunner::Mcp).unwrap();
    let registration = owner
        .server
        .panel_call(Dispatched {
            access: Access::Mutate,
            request: Request::Session(Session::Register {
                instance_ref: "codex-test".into(),
                native_session_id: "held".into(),
                workspace: None,
                request_key: "register-held".into(),
                cloud_completion: None,
            }),
        })
        .await
        .unwrap()
        .structured_content
        .unwrap();
    let session = registration["session_ref"]
        .as_str()
        .unwrap_or_else(|| panic!("registration failed: {registration}"));

    let sessions = home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("file-evidence.jsonl");
    let patch = "*** Begin Patch\n*** Add File: fixture.txt\n+fixture\n*** End Patch";
    let success = "Success. Updated the following files:\nA fixture.txt";
    let rows = [
        json!({"type":"session_meta","payload":{"id":"held","cwd":home}}),
        json!({"type":"turn_context","payload":{"turn_id":"prior-held","cwd":home}}),
        json!({"type":"response_item","payload":{"type":"custom_tool_call","call_id":"edit-1","name":"apply_patch","input":patch}}),
        json!({"timestamp":"2027-01-01T00:00:00Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"edit-1","output":success}}),
    ];
    fs::write(
        &rollout,
        rows.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let index = Connection::open(home.join("state_5.sqlite")).unwrap();
    index
        .execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)")
        .unwrap();
    index
        .execute(
            "INSERT INTO threads VALUES ('held', ?1)",
            [rollout.to_str().unwrap()],
        )
        .unwrap();
    drop(index);

    // Drive the same native owner and private cursor used by the inspector.
    // The trait's default fallback returns ordinary messages, without this receipt.
    let reply = owner
        .server
        .panel_call(Dispatched {
            access: Access::Read,
            request: Request::Session(Session::Messages {
                session_ref: session.into(),
                cursor: Some(FILE_EDITOR_MESSAGE_CURSOR.into()),
                last: None,
            }),
        })
        .await
        .unwrap()
        .structured_content
        .unwrap();
    let page = &reply["page"];
    assert_eq!(page["complete"], true, "{reply}");
    let parts = &page["messages"][0]["parts"];
    assert_eq!(parts[0]["input"], patch, "{reply}");
    assert_eq!(parts[0]["call_id"], "edit-1", "{reply}");
    assert_eq!(parts[1]["call_id"], "edit-1", "{reply}");
    assert_eq!(parts[1]["output"], success, "{reply}");
}
