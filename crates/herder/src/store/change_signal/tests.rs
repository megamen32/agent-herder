use super::*;

#[test]
fn deadlines_prioritize_the_full_pass_and_keep_it_independent_of_changes() {
    assert_eq!(deadline(10, 10, Some(10)), (10, Wake::Full));
    assert_eq!(deadline(10, 20, Some(5)), (10, Wake::Due));
    assert_eq!(deadline(10, 20, Some(15)), (15, Wake::Due));
    assert_eq!(deadline(10, 20, None), (20, Wake::Full));
}

#[test]
fn only_database_and_journal_paths_match() {
    let db = Path::new("/authority/state.db");
    for name in ["state.db", "state.db-wal", "state.db-journal"] {
        assert!(matching(db, &db.with_file_name(name)), "{name}");
    }
    for path in [
        "/other/state.db-wal",
        "/authority/state.db-shm",
        "/authority/receipts",
    ] {
        assert!(!matching(db, Path::new(path)), "{path}");
    }
}

#[test]
fn filesystem_hints_ignore_reads_but_accept_the_commit_marker_on_linux() {
    use notify::event::{AccessKind, AccessMode, ModifyKind};
    let db = Path::new("/authority/state.db");
    let open = EventKind::Access(AccessKind::Open(AccessMode::Read));
    assert!(!touches(Some(Topic::Callbacks), db, open, db));
    assert!(touches(
        Some(Topic::Callbacks),
        db,
        EventKind::Modify(ModifyKind::Any),
        &db.with_file_name("state.db-wal")
    ));
    assert!(touches(None, db, EventKind::Modify(ModifyKind::Any), db));
    assert!(!touches(None, db, open, db));
    #[cfg(target_os = "linux")]
    {
        assert!(touches(
            Some(Topic::Callbacks),
            db,
            open,
            &pulse::marker(db, Topic::Callbacks)
        ));
        assert!(!touches(
            Some(Topic::CodexCloud),
            db,
            open,
            &pulse::marker(db, Topic::Callbacks)
        ));
        assert!(Topic::for_setting("completion-outbox-v1") == Some(Topic::Callbacks));
        assert!(Topic::for_setting("codex-cloud-v1") == Some(Topic::CodexCloud));
        assert!(Topic::for_setting("unrelated").is_none());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_committed_outbox_write_notifies_an_independent_reader() {
    use crate::store::Writer;
    use notify::event::{AccessKind, AccessMode};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    Writer::create_file(&db).unwrap();
    pulse::prepare(&db, Topic::Callbacks).unwrap();
    let marker = pulse::marker(&db, Topic::Callbacks);
    let read =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |hint: notify::Result<notify::Event>| {
        if let Ok(hint) = hint
            && hint.paths.contains(&marker)
            && matches!(
                hint.kind,
                EventKind::Access(AccessKind::Open(AccessMode::Any))
            )
        {
            let _ = tx.send(());
        }
    })
    .unwrap();
    watcher
        .watch(dir.path(), RecursiveMode::NonRecursive)
        .unwrap();
    assert_eq!(
        Writer::open_file(&db)
            .unwrap()
            .put_setting_once("completion-outbox-v1", "fixture", "{}", "1")
            .unwrap(),
        crate::store::intents::SettingAdmission::Stored,
    );
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let value: String = read.query_row(
        "SELECT value_json FROM settings WHERE scope='completion-outbox-v1' AND setting_key='fixture'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(value, "{}");
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_watchdog_wait_does_not_consume_the_store_hint() {
    let signal = Signal::journal_only();
    signal.roster_changed();
    assert!(
        tokio::time::timeout(Duration::from_millis(1), signal.wait_for_change())
            .await
            .is_err()
    );
    tokio::time::timeout(Duration::from_secs(1), signal.wait_for_change())
        .await
        .expect("the next wait must still see the hint");
    assert_eq!(signal.take_changes(), Some(Wake::Roster));
}
