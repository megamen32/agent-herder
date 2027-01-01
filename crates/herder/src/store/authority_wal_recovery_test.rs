use super::*;
use std::process::Command;

const CHILD_DB: &str = "HERDER_WAL_RECOVERY_TEST_DB";

#[test]
fn authority_writes_survive_wal_unlink_and_process_restart() {
    if let Some(path) = std::env::var_os(CHILD_DB) {
        let path = PathBuf::from(path);
        drop(Writer::create_file(&path).unwrap());
        super::super::slow_disk::owner_store(&path);

        let writer = Writer::open_file(&path).unwrap();
        writer.insert_task("before", "owner", "active", "1").unwrap();
        let log = path.with_file_name("state.db-wal");
        std::fs::remove_file(&log).unwrap();
        writer.insert_task("after", "owner", "active", "2").unwrap();
        drop(writer);
        // No destructor may checkpoint the still-open pooled connection on exit.
        std::process::exit(0);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["authority_writes_survive_wal_unlink_and_process_restart", "--nocapture"])
        .env(CHILD_DB, &path)
        .output()
        .unwrap();
    assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stderr));
    let reader = Writer::open_read_only(&path).unwrap();
    let count: i64 = reader.connection().query_row(
        "SELECT count(*) FROM tasks WHERE task_id IN ('before','after')",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 2, "committed tasks must survive process exit after WAL unlink");
}
