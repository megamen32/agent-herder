//! Regression using the actual owner pool and a process exit, not a SQLite
//! connection drop (which can hide the bug by checkpointing at shutdown).
use super::*;
use crate::application::scoped_stop::ScopedAuthority;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

const CHILD: &str = "HERDER_TEST_WAL_UNLINK_DATABASE";

#[test]
fn an_unlinked_wal_does_not_lose_authority_writes_on_restart() {
    if let Some(path) = std::env::var_os(CHILD) {
        let path = PathBuf::from(path);
        let owner = ScopedAuthority::new(
            path.clone(),
            path.with_file_name("gate"),
            "v5-fixture".into(),
        )
        .unwrap();
        owner.enable_wal().unwrap();
        let write = |key| {
            let (_gate, writer) = owner.lock_bounded(Duration::from_secs(5)).unwrap();
            writer.insert_task(key, "owner", "open", "now").unwrap();
        };
        write("before-unlink");
        println!("authority-wal-ready");
        std::io::stdout().flush().unwrap();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line, "write\n");
        write("after-unlink");
        // Exercise the guard even if an old profile validator has closed
        // a raw descriptor, dropping the SQLite process's POSIX locks.
        #[cfg(target_os = "linux")]
        drop(std::fs::File::open(&path).unwrap());
        println!("authority-wal-recovered");
        std::io::stdout().flush().unwrap();
        line.clear();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line, "exit\n");
        std::process::exit(0);
    }

    let (root, path, gate) = super::super::v4_fixture();
    drop(gate);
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
    let removed = ready.then(|| std::fs::remove_file(&wal));
    let sent = writeln!(input, "write");
    let recovered = sent.is_ok() && output.any(|line| line.unwrap() == "authority-wal-recovered");
    // Open/close from a separate process with the unmodified SQLite
    // defaults. Do not create a replacement WAL if recovery did not run.
    let other = (recovered && wal.exists()).then(|| {
        let db = Connection::open(&path)?;
        db.query_row("SELECT count(*) FROM tasks", [], |row| row.get::<_, i64>(0))
    });
    let survived_other_close = wal.exists();
    #[cfg(target_os = "linux")]
    let deleted = std::fs::read_dir(format!("/proc/{}/fd", child.id())).map(|fds| {
        fds.flatten()
            .filter_map(|entry| std::fs::read_link(entry.path()).ok())
            .filter(|target| {
                target.starts_with(path.parent().unwrap())
                    && target.to_string_lossy().ends_with(" (deleted)")
            })
            .collect::<Vec<_>>()
    });
    let _ = writeln!(input, "exit");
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
    assert_eq!(other.unwrap().unwrap(), 2);
    assert!(
        survived_other_close,
        "an older SQLite client removed the live WAL on close"
    );
    #[cfg(target_os = "linux")]
    {
        let deleted = deleted.unwrap();
        assert!(deleted.is_empty(), "detached authority files: {deleted:?}");
    }

    let snapshots: Vec<_> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|entry| {
            entry
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("authority-rescue-")
        })
        .collect();
    assert_eq!(snapshots.len(), 1);
    let rescue = Writer::open_read_only(&snapshots[0].join("state.db")).unwrap();
    let task: String = rescue
        .connection()
        .query_row("SELECT task_id FROM tasks", [], |row| row.get(0))
        .unwrap();
    assert_eq!(task, "before-unlink");
}
