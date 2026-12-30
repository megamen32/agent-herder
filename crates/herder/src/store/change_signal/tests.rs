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
    for path in ["/other/state.db-wal", "/authority/state.db-shm", "/authority/receipts"] {
        assert!(!matching(db, Path::new(path)), "{path}");
    }
}
