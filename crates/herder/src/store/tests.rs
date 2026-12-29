use super::*;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::test_support::v4_fixture;

#[test]
fn v4_migration_wrong_version_rolls_back_without_tables() {
    let mut c = Connection::open_in_memory().unwrap();
    c.pragma_update(None, "user_version", 2).unwrap();
    let tx = c.transaction().unwrap();
    assert!(
        tx.execute_batch(include_str!("migration_v3_v4.sql"))
            .is_err()
    );
    drop(tx);
    let version: i32 = c
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    let count: i64 = c
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'session_search_%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!((version, count), (2, 0));
}

#[test]
fn v4_migration_rolls_back_after_fts_creation_fails_later() {
    let mut c = Connection::open_in_memory().unwrap();
    c.pragma_update(None, "user_version", 3).unwrap();
    c.execute_batch("CREATE TABLE session_search_state (existing TEXT)")
        .unwrap();
    let tx = c.transaction().unwrap();
    assert!(
        tx.execute_batch(include_str!("migration_v3_v4.sql"))
            .is_err()
    );
    drop(tx);
    let version: i32 = c
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    let count: i64 = c
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='session_search_fts'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!((version, count), (3, 0));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn migrated_v4_reopens_and_fences_old_v3_writer() {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let root = std::env::temp_dir().join(format!(
        "herder-search-v4-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _cleanup = Cleanup(root.clone());
    let path = root.join("state.db");
    let initial = Writer::create_file(&path).unwrap();
    drop(initial);
    let mut migration = Connection::open(&path).unwrap();
    for script in [
        include_str!("migration_v1_v2.sql"),
        include_str!("migration_v2_v3.sql"),
    ] {
        let tx = migration.transaction().unwrap();
        tx.execute_batch(script).unwrap();
        tx.commit().unwrap();
    }
    let gate_path = root.join("gate");
    let gate_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&gate_path)
        .unwrap();
    let meta = gate_file.metadata().unwrap();
    let gate =
        crate::application::target_gate::acquire_pinned(&gate_path, meta.dev(), meta.ino())
            .unwrap();
    let mut provision = Writer::open_file(&path).unwrap();
    assert!(
        provision
            .initialize_fresh_stop_authority(&gate, "generation", "now")
            .unwrap()
    );
    provision
        .insert_task("kept", "p", "prepared", "now")
        .unwrap();
    drop(provision);
    let mut old = Writer::open_file(&path).unwrap();
    Writer::open_file(&path)
        .unwrap()
        .migrate_search_v4(&gate)
        .unwrap();
    assert!(
        old.insert_task("old-write", "p", "prepared", "now")
            .is_err()
    );
    let old_address = crate::domain::address::SessionAddress {
        instance: crate::domain::address::InstanceRef {
            node: crate::domain::address::NodeRef("n".into()),
            instance_id: "i".into(),
        },
        native_session_id: "old-native".into(),
    };
    assert!(
        crate::search::index::update_session(
            old.connection_mut(),
            &old_address,
            "old",
            "forbidden",
            false
        )
        .is_err()
    );
    drop(old);
    let mut fresh = Writer::open_file(&path).expect("valid v4 should reopen");
    fresh
        .insert_task("new-write", "p", "prepared", "now")
        .unwrap();
    let kept: i64 = fresh
        .connection
        .query_row("SELECT count(*) FROM tasks WHERE task_id='kept'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(kept, 1);
    let leaked: i64 = fresh.connection.query_row("SELECT count(*) FROM session_search_fts WHERE session_search_fts MATCH 'forbidden'", [], |r| r.get(0)).unwrap();
    assert_eq!(
        leaked, 0,
        "old-writer FTS changes must roll back with fenced state"
    );
    let address = crate::domain::address::SessionAddress {
        instance: crate::domain::address::InstanceRef {
            node: crate::domain::address::NodeRef("n".into()),
            instance_id: "i".into(),
        },
        native_session_id: "native".into(),
    };
    crate::search::index::update_session(
        fresh.connection_mut(),
        &address,
        "snapshot",
        "hello indexed",
        false,
    )
    .unwrap();
    let count: i64 = fresh
        .connection
        .query_row(
            "SELECT count(*) FROM session_search_fts WHERE session_search_fts MATCH 'indexed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    drop(fresh);
    migration
        .execute_batch("DROP TRIGGER v4_search_state_update_fence")
        .unwrap();
    assert!(
        Writer::open_file(&path).is_err(),
        "missing v4 fence must fail schema identity"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn migration_v5_preserves_legacy_corpus_and_fences_old_writer() {
    let (_root, path, gate) = v4_fixture();
    let address = crate::domain::address::SessionAddress {
        instance: crate::domain::address::InstanceRef {
            node: crate::domain::address::NodeRef("node".into()),
            instance_id: "instance".into(),
        },
        native_session_id: "native".into(),
    };
    let mut old = Writer::open_file(&path).unwrap();
    old.insert_task("kept", "principal", "prepared", "now")
        .unwrap();
    crate::search::index::update_session(
        old.connection_mut(),
        &address,
        "snapshot",
        "preserved needle",
        false,
    )
    .unwrap();
    Writer::open_file(&path)
        .unwrap()
        .migrate_search_v5(&gate)
        .unwrap();
    let fresh = Writer::open_file(&path).expect("exact v5 must reopen");
    Writer::validate_scoped_schema(fresh.connection()).unwrap();
    assert_eq!(
        fresh
            .connection()
            .pragma_query_value(None, "user_version", |r| r.get::<_, i32>(0))
            .unwrap(),
        5
    );
    assert_eq!(
        fresh
            .connection()
            .query_row("SELECT count(*) FROM tasks WHERE task_id='kept'", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let rows: Vec<(i64, String, String, bool)> = fresh
        .connection()
        .prepare("SELECT message_no, role, content, is_final FROM session_search_messages")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_>>()
        .unwrap();
    assert_eq!(
        rows,
        vec![(0, "legacy".into(), "preserved needle".into(), false)]
    );
    for table in ["session_search_fts", "session_search_trigrams"] {
        let sql = format!("SELECT count(*) FROM {table} WHERE {table} MATCH 'needle'");
        assert_eq!(
            fresh
                .connection()
                .query_row(&sql, [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    assert!(
        old.insert_task("stale", "principal", "prepared", "now")
            .is_err()
    );
    assert!(
        crate::search::index::update_session(
            old.connection_mut(),
            &address,
            "stale-snapshot",
            "forbidden",
            false,
        )
        .is_err()
    );
    assert_eq!(fresh.connection().query_row("SELECT count(*) FROM session_search_fts WHERE session_search_fts MATCH 'forbidden'", [], |r|r.get::<_, i64>(0)).unwrap(), 0);
    let readonly = Writer::open_read_only(&path).unwrap();
    assert_eq!(
        readonly
            .connection()
            .query_row(
                "SELECT count(*) FROM session_search_messages WHERE message_no>0",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert!(
        Writer::open_file(&path)
            .unwrap()
            .migrate_search_v5(&gate)
            .is_err()
    );
    fresh
        .connection()
        .execute_batch("DROP TRIGGER v5_search_message_update_fence")
        .unwrap();
    assert!(
        Writer::open_file(&path).is_err(),
        "missing v5 fence must fail exact schema validation"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn migration_v5_requires_explicit_upgrade_and_exact_gate() {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let (root, path, _gate) = v4_fixture();
    for writer in [
        Writer::open_file(&path).unwrap(),
        Writer::open_read_only(&path).unwrap(),
    ] {
        assert_eq!(
            writer
                .connection()
                .pragma_query_value(None, "user_version", |r| r.get::<_, i32>(0))
                .unwrap(),
            4
        );
        assert_eq!(
            writer
                .connection()
                .query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE name='session_search_messages'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
    }
    let other_path = root.path().join("other-gate");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&other_path)
        .unwrap();
    let meta = file.metadata().unwrap();
    let other_gate =
        crate::application::target_gate::acquire_pinned(&other_path, meta.dev(), meta.ino())
            .unwrap();
    assert!(
        Writer::open_file(&path)
            .unwrap()
            .migrate_search_v5(&other_gate)
            .is_err()
    );
    let unchanged = Writer::open_file(&path).unwrap();
    assert_eq!(
        unchanged
            .connection()
            .pragma_query_value(None, "user_version", |r| r.get::<_, i32>(0))
            .unwrap(),
        4
    );
    assert_eq!(
        unchanged
            .connection()
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name='session_search_messages'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn migration_v5_rejects_tampered_v4_without_adding_tables() {
    let (_root, path, gate) = v4_fixture();
    let writer = Writer::open_file(&path).unwrap();
    writer
        .connection()
        .execute_batch("DROP TRIGGER v4_search_state_update_fence")
        .unwrap();
    assert!(writer.migrate_search_v5(&gate).is_err());
    let conn = Connection::open(&path).unwrap();
    assert_eq!(
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i32>(0))
            .unwrap(),
        4
    );
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='session_search_messages'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn open_rejects_partial_v2_even_when_number_is_two() {
    let path = std::env::temp_dir().join(format!(
        "herder-partial-v2-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());
    let w = Writer::create_file(&path).unwrap();
    w.insert_task("keep", "p", "prepared", "now").unwrap();
    drop(w);
    let c = Connection::open(&path).unwrap();
    c.pragma_update(None, "user_version", 2).unwrap();
    drop(c);
    assert!(Writer::open_file(&path).is_err());
    let c = Connection::open(&path).unwrap();
    assert_eq!(
        c.query_row("SELECT count(*) FROM tasks WHERE task_id='keep'", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    c.pragma_update(None, "user_version", 1).unwrap();
    c.execute_batch(include_str!("migration_v1_v2.sql"))
        .unwrap();
    assert!(Writer::open_file(&path).is_ok());
    c.execute_batch("DROP TRIGGER v2_no_replace_session_bindings")
        .unwrap();
    assert!(Writer::open_file(&path).is_err());
    c.execute_batch("CREATE TRIGGER v2_no_replace_session_bindings BEFORE INSERT ON session_bindings BEGIN SELECT 1; END;").unwrap();
    assert!(Writer::open_file(&path).is_err());
}

#[test]
fn file_writer_refuses_unknown_version_and_preserves_existing_file() {
    let path = std::env::temp_dir().join(format!(
        "herder-fence-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());
    let w = Writer::create_file(&path).unwrap();
    w.insert_task("one", "p", "prepared", "now").unwrap();
    assert!(Writer::create_file(&path).is_err());
    let external = Connection::open(&path).unwrap();
    external.pragma_update(None, "user_version", 3).unwrap();
    assert!(w.insert_task("two", "p", "prepared", "now").is_err());
    drop(w);
    drop(external);
    assert!(Writer::open_file(&path).is_err());
    let external = Connection::open(&path).unwrap();
    let count: i64 = external
        .query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn matching_writer_writes_and_version_change_fences_existing_connection() -> Result<()> {
    let writer = Writer::temporary()?;
    let version: i32 =
        writer
            .connection
            .query_row("SELECT herder_writer_version()", [], |row| row.get(0))?;
    assert_eq!(version, 1);
    writer.insert_task("good", "p", "working", "now")?;
    writer.connection.pragma_update(None, "user_version", 2)?;
    let error = writer
        .insert_task("bad", "p", "working", "now")
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported schema version for writer"),
        "{error}"
    );
    let count: i64 = writer
        .connection
        .query_row("SELECT count(*) FROM tasks", [], |row| row.get(0))?;
    assert_eq!(count, 1);
    Ok(())
}

#[test]
fn unregistered_connection_cannot_write() -> Result<()> {
    let connection = Connection::open_in_memory()?;
    connection.execute_batch(&format!("BEGIN EXCLUSIVE;\n{SCHEMA}\nCOMMIT;"))?;
    let error = connection
        .execute(
            "INSERT INTO tasks VALUES ('bad', 'p', 'working', 'now', 'now', NULL, NULL)",
            [],
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("herder_writer_version"),
        "{error}"
    );
    let count: i64 =
        connection.query_row("SELECT count(*) FROM tasks", [], |row| row.get(0))?;
    assert_eq!(count, 0);
    Ok(())
}

/// Every tick of the owner opens this store several times: a file whose schema
/// did not change since it was checked must not be compared object by object.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn an_unchanged_schema_is_compared_once_and_a_changed_one_again() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_root, path, _gate) = test_support::v4_fixture();
    let steps = std::sync::Arc::new(AtomicUsize::new(0));
    let check = || {
        let db = Connection::open(&path).unwrap();
        let seen = steps.clone();
        db.progress_handler(1, Some(move || { seen.fetch_add(1, Ordering::Relaxed); false })).unwrap();
        steps.store(0, Ordering::Relaxed);
        let result = Writer::validate_scoped_schema(&db);
        (result.is_ok(), steps.load(Ordering::Relaxed))
    };
    assert!(check().0);
    let (valid, again) = check();
    assert!(valid);
    assert!(again < 50, "checking an unchanged schema took {again} steps");
    Connection::open(&path).unwrap().execute_batch("CREATE TABLE foreign_object(x)").unwrap();
    assert!(!check().0);
    assert!(!check().0, "a refusal is never remembered as valid");
    Connection::open(&path).unwrap().execute_batch("DROP TABLE foreign_object").unwrap();
    assert!(check().0);
}

/// The production owner stores live behind a symlinked directory; the gate lock
/// accepts that path, so the upgrade must accept it too.
#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v5_upgrade_accepts_a_store_reached_through_a_symlinked_directory() {
    use std::os::unix::fs::MetadataExt;
    let (_root, path, gate) = test_support::v4_fixture();
    drop(gate);
    let links = tempfile::tempdir().unwrap();
    let link = links.path().join("authority");
    std::os::unix::fs::symlink(path.parent().unwrap(), &link).unwrap();
    let gate_path = link.join("gate");
    let meta = std::fs::symlink_metadata(&gate_path).unwrap();
    let gate = crate::application::target_gate::acquire_pinned(&gate_path, meta.dev(), meta.ino()).unwrap();
    Writer::open_file(&link.join("state.db")).unwrap().migrate_search_v5(&gate).unwrap();
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v5_upgrade_refusal_names_its_reason() {
    let (_root, path, _gate) = test_support::v4_fixture();
    let (_other_root, _, other_gate) = test_support::v4_fixture();
    let error = Writer::open_file(&path).unwrap().migrate_search_v5(&other_gate).unwrap_err();
    assert!(error.to_string().contains("directory of its gate"), "{error}");
}

#[test]
fn open_read_only_records_the_callers_site() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("state.db");
    drop(Writer::create_file(&path).unwrap());
    let writer = Writer::open_read_only(&path).unwrap();
    let site = writer.holder_site().expect("reader site recorded");
    assert!(
        site.file().replace('\\', "/").ends_with("store/tests.rs"),
        "reader site should identify its caller, got {}",
        site.file()
    );
}
