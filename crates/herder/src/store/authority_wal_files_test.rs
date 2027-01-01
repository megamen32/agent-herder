//! Regression using the actual owner pool and a process exit, not a SQLite
//! connection drop (which can hide the bug by checkpointing at shutdown).
use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

const CHILD: &str = "HERDER_TEST_WAL_UNLINK_DATABASE";

#[test]
fn an_unlinked_wal_does_not_lose_authority_writes_on_restart() {
    if let Some(path) = std::env::var_os(CHILD) {
        let path = PathBuf::from(path);
        super::super::slow_disk::owner_store(&path);
        let write = |key| {
            Writer::open_file(&path)
                .unwrap()
                .insert_task(key, "owner", "open", "now")
                .unwrap();
        };
        write("before-unlink");
        println!("authority-wal-ready");
        std::io::stdout().flush().unwrap();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line, "write\n");
        write("after-unlink");
        std::process::exit(0);
    }

    let (_root, path, _gate) = super::super::v4_fixture();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "store::authority::wal_files_test::an_unlinked_wal_does_not_lose_authority_writes_on_restart",
            "--nocapture",
        ])
        .env(CHILD, &path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = output.any(|line| line.unwrap() == "authority-wal-ready");
    let wal = path.with_file_name("state.db-wal");
    let removed = ready.then(|| std::fs::remove_file(wal));
    let sent = writeln!(input, "write");
    drop(input);
    let status = child.wait().unwrap();
    assert!(ready, "child did not start: {status}");
    removed.unwrap().unwrap();
    sent.unwrap();
    assert!(status.success(), "write failed: {status}");

    let restarted = Writer::open_read_only(&path).unwrap();
    let count: i64 = restarted
        .connection()
        .query_row(
            "SELECT count(*) FROM tasks WHERE task_id IN ('before-unlink', 'after-unlink')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 2, "committed authority writes must survive restart");
}
