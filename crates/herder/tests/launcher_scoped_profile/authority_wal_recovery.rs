//! Real-process regression for an unlinked authority WAL.
use super::*;
use serde_json::json;
use std::os::unix::fs::MetadataExt;
use rusqlite::OpenFlags;

#[test]
fn unlinked_wal_preserves_subsequent_authority_writes_after_restart() {
    // All files and the fake Codex adapter belong to this test, never a live owner.
    let f = Fixture::new_in(&std::env::temp_dir());
    let profile = codex_fixture_profile(&f, "fake-thread");
    fs::write(&f.profile, profile.to_string()).unwrap();
    let mut owner = FixtureChild(launch_recovery_owner(&f));

    let created = call_opencode_fixture(
        &mut owner.0,
        "session_create",
        json!({
            "instance_ref": "codex-test",
            "prompt": "WAL recovery fixture",
            "request_key": "before-unlink"
        }),
    );
    let session = created["create"]["session_ref"]
        .as_str()
        .unwrap_or_else(|| panic!("fixture session was not created: {created}"))
        .to_owned();

    let wal = f.root.join("state.db-wal");
    let before = fs::metadata(&wal).expect("the running owner has a WAL");
    let fds = fs::read_dir(format!("/proc/{}/fd", owner.0.id())).unwrap();
    let open_wal = fds
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            fs::metadata(path).is_ok_and(|m| m.dev() == before.dev() && m.ino() == before.ino())
        })
        .expect("the running owner itself holds the WAL open");
    fs::remove_file(&wal).unwrap();
    assert_eq!(
        fs::metadata(open_wal).unwrap().nlink(),
        0,
        "the original open WAL must actually be unlinked"
    );

    // This writes a new durable intent and task, not just the fake native file.
    let archive_key = "after-wal-unlink";
    let archived = call_opencode_fixture(
        &mut owner.0,
        "session_archive",
        json!({"session_ref": session, "request_key": archive_key}),
    );
    assert_eq!(archived["archived"], true, "{archived}");
    assert_eq!(archived["effect"], "confirmed", "{archived}");

    owner.0.kill().unwrap();
    owner.0.wait().unwrap();
    drop(owner);

    let _restarted = FixtureChild(launch_recovery_owner(&f));
    // Check both the pre-unlink binding and the post-unlink task via a separate
    // read-only connection; never repeat the native archive to discover its state.
    let db = Connection::open_with_flags(&f.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let binding: i64 = db
        .query_row(
            "SELECT count(*) FROM session_bindings WHERE session_ref=?1",
            [&session],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(binding, 1, "the session binding must survive the restart");
    let (state, status): (String, String) = db
        .query_row(
            "SELECT i.state,t.status FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.request_key=?1",
            [archive_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("the acknowledged post-unlink write must survive the restart");
    assert_eq!((state.as_str(), status.as_str()), ("confirmed", "completed"));
}
