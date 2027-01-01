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
    assert!(!touches(Topic::Callbacks, db, open, db));
    assert!(touches(
        Topic::Callbacks,
        db,
        EventKind::Modify(ModifyKind::Any),
        &db.with_file_name("state.db-wal")
    ));
    #[cfg(target_os = "linux")]
    {
        assert!(touches(
            Topic::Callbacks,
            db,
            open,
            &pulse::marker(db, Topic::Callbacks)
        ));
        assert!(!touches(
            Topic::CodexCloud,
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

#[test]
fn settling_a_change_invalidates_only_that_database_and_rescan_invalidates_all() {
    let root = tempfile::tempdir().unwrap();
    let signal = Signal::new(Topic::Callbacks);
    let a = root.path().join("a.db");
    let b = root.path().join("b.db");
    Connection::open(&a).unwrap();
    Connection::open(&b).unwrap();
    assert_eq!(signal.revision(&a), None);
    {
        let mut state = signal.state.lock().unwrap();
        let revision = state.next_revision();
        state
            .revisions
            .extend([(a.clone(), revision), (b.clone(), revision)]);
        state.dirty.insert(a.clone());
    }
    assert_eq!(signal.revision(&a), None);
    assert_eq!(signal.revision(&b), Some(1));
    assert_eq!(
        signal.state.lock().unwrap().settle(),
        Some(Wake::Changed(HashSet::from([a.clone()])))
    );
    assert_eq!(signal.revision(&a), Some(2));
    assert_eq!(signal.revision(&b), Some(1));
    signal.roster_changed();
    assert_eq!(signal.revision(&b), None);
    assert_eq!(signal.state.lock().unwrap().settle(), Some(Wake::Roster));
    assert_eq!(signal.revision(&a), Some(3));
    assert_eq!(signal.revision(&b), Some(3));
}
