//! Exercise the real pooled store in separate processes, bypassing SQLite's
//! normal close-time checkpoint to model a service restart.
use super::*;
use std::os::unix::fs::MetadataExt;
use std::process::Command;

#[test]
fn deleted_wal_writes_survive_authority_restart() {
    const TEST: &str = "store::authority::wal_regression::deleted_wal_writes_survive_authority_restart";
    const DB: &str = "HERDER_TEST_DELETED_WAL_DB";
    const PHASE: &str = "HERDER_TEST_DELETED_WAL_PHASE";
    if let Some(path) = std::env::var_os(DB).map(PathBuf::from) {
        let expected = ["before", "after"];
        if std::env::var(PHASE).unwrap() == "write" {
            let init = Writer::create_file(&path).unwrap();
            init.connection().execute_batch("CREATE TABLE wal_test (value TEXT NOT NULL)").unwrap();
            init.connection().query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).unwrap();
            drop(init);
            let meta = path.metadata().unwrap();
            register(&path, (meta.dev(), meta.ino())).unwrap();
            let append = |value: &str| {
                Writer::open_file(&path).unwrap().connection()
                    .execute("INSERT INTO wal_test VALUES (?1)", [value]).unwrap();
            };
            append(expected[0]);
            std::fs::remove_file(path.with_file_name("state.db-wal")).unwrap();
            append(expected[1]);
        } else {
            let reader = Writer::open_read_only(&path).unwrap();
            let mut query = reader.connection().prepare("SELECT value FROM wal_test ORDER BY rowid").unwrap();
            let values = query.query_map([], |row| row.get::<_, String>(0)).unwrap()
                .collect::<Result<Vec<_>>>().unwrap();
            assert_eq!(values, expected);
        }
        std::process::exit(0);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    for phase in ["write", "restart"] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env(DB, &path).env(PHASE, phase).output().unwrap();
        assert!(output.status.success(), "{phase}: {}\n{}", String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr));
    }
}
