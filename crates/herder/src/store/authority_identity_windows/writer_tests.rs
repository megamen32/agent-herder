//! Native isolated writer proof. No public writer or real owner data.
use super::*;
use super::super::{
    Writer,
    intents::{NewIntent, PrepareResult},
    windows_private_fs::{PublishOutcome, with_owner_private_security_attributes},
};
use std::{
    cell::Cell,
    fs::OpenOptions,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::PathBuf,
};

#[link(name="kernel32")]
unsafe extern "system" {
    fn CreateDirectoryW(name:*const u16, security:*const c_void) -> i32;
}

fn fixture() -> (tempfile::TempDir, PathBuf, PrivateDir, NativeStoreBinding) {
    let temp = tempfile::tempdir().unwrap();
    let protected = temp.path().join("herder-owner-home");
    let wide: Vec<u16> = protected.as_os_str().encode_wide().chain([0]).collect();
    with_owner_private_security_attributes(|attributes| {
        if unsafe { CreateDirectoryW(wide.as_ptr(),attributes) } == 0 {
            Err(io::Error::last_os_error())
        } else { Ok(()) }
    }).unwrap();
    let anchor = OpenOptions::new().access_mode(0x00120089|0x20)
        .share_mode(1).custom_flags(0x00200000|0x02000000).open(&protected).unwrap();
    let root = PrivateDir::from_preverified_anchor(anchor).unwrap();
    bootstrap_at(&root, &protected, "fixture-v6-writer").unwrap();
    let binding = register_native_store_at(&root, &protected).unwrap();
    (temp, protected, root, binding)
}

fn intent<'a>(id: &'a str, task: &'a str, key: &'a str, hash: &'a str) -> NewIntent<'a> {
    NewIntent {
        intent_id: id, task_id: task, principal: "fixture-principal",
        target: "fixture-session", request_key: key, payload_hash: hash,
        now: "2026-12-29T00:00:00Z", retain_until: "2026-12-30T00:00:00Z",
    }
}

#[test]
fn native_v6_writer_retains_gate_and_prepares_real_intent_atomically() {
    let (_temp, protected, root, binding) = fixture();
    let gate_path = protected.join("authority/gate");
    let db = protected.join("authority/state.db");
    let store = store_authority::store(binding.path());
    {
        // Re-registering the same proof must keep the ordinary writer lane.
        // Keep its ticket and native root lock both busy. The next request
        // must see SQL_BUSY from reservation, not an attempted native lock.
        let permit = store.writer(Wait::Try).unwrap();
        store_authority::register_native_windows(&binding).unwrap();
        let root_guard = existing_bootstrap_lock(&root).unwrap();
        let called = Cell::new(false);
        let refusal = with_native_writer_at(&root,&protected,&binding,Wait::Try,
            |_| {called.set(true); Ok(())}).unwrap_err();
        assert!(matches!(refusal.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(code, _))
                if code.code == rusqlite::ErrorCode::DatabaseBusy));
        assert!(!called.get());
        drop(root_guard);
        drop(permit);
    }
    {
        let a = root.open_dir(OsStr::new("authority")).unwrap();
        let gate = a.open_file(OsStr::new("gate"),PrivateFilePolicy::OwnerPrivate).unwrap();
        let id = gate.identity;
        drop(gate);
        let held = a.try_lock_existing(OsStr::new("gate"),id).unwrap();
        let before = std::fs::read(&db).unwrap();
        let called = Cell::new(false);
        assert!(with_native_writer_at(&root,&protected,&binding,Wait::Try,|_| {called.set(true); Ok(())}).is_err());
        assert!(!called.get());
        assert_eq!(std::fs::read(&db).unwrap(),before);
        drop(held);
    }
    let created = intent("intent-1","task-1","request-1","hash-1");
    assert_eq!(with_native_writer_at(&root,&protected,&binding,Wait::Try,|w| {
        // The single pool ticket remains held for the entire native writer.
        assert!(store.writer(Wait::Try).is_err());
        // Retained handles deny deletion/renaming of either exact object.
        assert!(std::fs::rename(&db, protected.join("authority/moved.db")).is_err());
        assert!(std::fs::rename(&gate_path, protected.join("authority/moved-gate")).is_err());
        w.prepare_intent(&created)
    }).unwrap(), PrepareResult::Created{intent_id:"intent-1".into(),task_id:"task-1".into()});
    // New request after closing every connection and releasing both locks:
    // repeat same key resolves the old IDs; a different hash conflicts.
    let repeat = intent("new-intent","new-task","request-1","hash-1");
    assert_eq!(with_native_writer_at(&root,&protected,&binding,Wait::Try,|w| w.prepare_intent(&repeat)).unwrap(),
        PrepareResult::Existing{intent_id:"intent-1".into(),task_id:"task-1".into()});
    let conflict = intent("conflicting-intent","conflicting-task","request-1","hash-2");
    assert_eq!(with_native_writer_at(&root,&protected,&binding,Wait::Try,|w| w.prepare_intent(&conflict)).unwrap(),
        PrepareResult::Conflict{intent_id:"intent-1".into(),task_id:"task-1".into()});
    // The common decision inserts the task first but the repeated intent ID
    // fails on the second insert. The actual database must roll back both.
    let partial = intent("intent-1","partial-task","request-2","hash-2");
    assert!(with_native_writer_at(&root,&protected,&binding,Wait::Try,|w| w.prepare_intent(&partial)).is_err());

    assert!(Writer::open_file(&db).is_err(), "generic v6 writer stays closed");
    {
        let raw = Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        super::super::authority_identity_candidate::writer_version(&raw, 5).unwrap();
        assert!(raw.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES('stale','p','prepared','now','now')", []).is_err(),
            "stale v5 writer was admitted by a v6 trigger");
    }
    let lock = existing_bootstrap_lock(&root).unwrap();
    let (_native, _seed, reader) = read_verified_bootstrap(&root,&protected,&lock).unwrap();
    let tasks: i64 = reader.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0)).unwrap();
    let intents: i64 = reader.query_row("SELECT COUNT(*) FROM intents", [], |r| r.get(0)).unwrap();
    let task: String = reader.query_row("SELECT task_id FROM intents WHERE intent_id='intent-1' AND state='prepared'", [], |r| r.get(0)).unwrap();
    assert_eq!((tasks,intents,task.as_str()),(1,1,"task-1"));
    assert!(!protected.join("authority/state.db-journal").exists());
    assert!(!protected.join("authority/state.db-wal").exists());
    let stats = store.stats().unwrap();
    assert_eq!(stats.writer_opens,4, "actual native opens use the common pool");
    assert_eq!(stats.reuses,0, "native connections never outlive their gate");
    assert!(stats.writer_try_busy >= 2);
}

#[test]
fn native_v6_writer_refuses_foreign_actual_handle_and_canonical_v5() {
    let (_temp, protected, root, binding) = fixture();
    let db = protected.join("authority/state.db");
    let bytes = std::fs::read(&db).unwrap();
    let mut reservation = store_authority::store(binding.path()).writer(Wait::Try).unwrap();
    let root_lock = existing_bootstrap_lock(&root).unwrap();
    let (native, _seed, reader) = read_verified_bootstrap(&root,&protected,&root_lock).unwrap();
    let RetainedAuthority { authority, gate, database, expected, .. } = native;
    let (gate_id, database_id) = (gate.identity,database.identity);
    drop(gate); drop(reader); drop(database);
    let gate_lock = authority.try_lock_existing(OsStr::new("gate"),gate_id).unwrap();
    // A byte-identical, protected file with a different Windows FILE_ID.
    assert!(matches!(gate_lock.publish_new(OsStr::new("stage-foreign"),OsStr::new("foreign.db"),&bytes).unwrap(),
        PublishOutcome::Verified(_)));
    let foreign = protected.join("authority/foreign.db");
    assert!(RetainedV6Writer::open(&mut reservation,&authority,gate_lock,database_id,expected.clone(),&foreign).is_err(),
        "writer accepted the foreign SQLite handle");
    assert_eq!(std::fs::read(&db).unwrap(),bytes);
    assert_eq!(std::fs::read(&foreign).unwrap(),bytes);

    // Same exact protected leaf and file identity, but canonical v5 bytes.
    // Rewrite only this disposable fixture before the attempted admission.
    let reference = Writer::reference_connection(5).unwrap();
    let legacy = reference.serialize("main").unwrap().to_vec();
    std::fs::write(&db,&legacy).unwrap();
    let gate_lock = authority.try_lock_existing(OsStr::new("gate"),gate_id).unwrap();
    let pinned = gate_lock.pin_existing_sqlite(OsStr::new("state.db"),database_id).unwrap();
    assert_eq!(pinned.identity,database_id);
    drop(pinned);
    assert!(RetainedV6Writer::open(&mut reservation,&authority,gate_lock,database_id,expected,&db).is_err(),
        "canonical v5 was admitted on the Windows v6 path");
    assert_eq!(std::fs::read(&db).unwrap(),legacy);
}

#[test]
fn native_v6_writer_refuses_tampered_schema_and_existing_sidecar() {
    let (_temp, protected, root, binding) = fixture();
    let db = protected.join("authority/state.db");
    let before = std::fs::read(&db).unwrap();
    let journal = protected.join("authority/state.db-journal");
    std::fs::write(&journal,b"unverified fixture journal").unwrap();
    let called = Cell::new(false);
    assert!(with_native_writer_at(&root,&protected,&binding,Wait::Try,|_| {called.set(true); Ok(())}).is_err());
    assert!(!called.get(), "sidecar reached the write decision");
    assert_eq!(std::fs::read(&journal).unwrap(),b"unverified fixture journal");
    assert_eq!(std::fs::read(&db).unwrap(),before);
    std::fs::remove_file(&journal).unwrap();
    Connection::open_with_flags(&db,rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap()
        .execute_batch("DROP TRIGGER v1_guard_tasks_insert").unwrap();
    let tampered = std::fs::read(&db).unwrap();
    assert!(with_native_writer_at(&root,&protected,&binding,Wait::Try,|_| {called.set(true); Ok(())}).is_err());
    assert!(!called.get(), "invalid schema reached the write decision");
    assert_eq!(std::fs::read(&db).unwrap(),tampered);
}
