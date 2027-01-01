//! Real files and a process restart, without adapters or live owner profiles.
use super::{authority, Writer};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::fs::MetadataExt,
    path::Path,
    process::{Child, Command, Stdio},
};

const DB: &str = "HERDER_WAL_REGRESSION_DB";
const PHASE: &str = "HERDER_WAL_REGRESSION_PHASE";
const TEST: &str = "store::authority_wal_test::unlinked_wal_survives_restart";
const READY: &str = "authority regression: ready";

fn worker(path: &Path) {
    let phase = env::var(PHASE).unwrap();
    if phase == "competing" {
        let error = Writer::open_file(path)
            .err()
            .expect("another process owns the writer");
        assert!(error.to_string().contains("open it read-only"), "{error}");
        let reader = Writer::open_read_only(path).unwrap();
        assert_eq!(
            reader
                .get_setting("wal-regression", "before")
                .unwrap()
                .as_deref(),
            Some("true")
        );
        return;
    }
    let identity = fs::symlink_metadata(path).unwrap();
    authority::register(path, (identity.dev(), identity.ino())).unwrap();
    if phase == "restart" {
        let w = Writer::open_read_only(path).unwrap();
        for key in ["before", "after"] {
            assert_eq!(
                w.get_setting("wal-regression", key).unwrap().as_deref(),
                Some("true"),
                "{key} write missing after restart"
            );
        }
        return;
    }
    let mut writer = Writer::open_file(path).unwrap();
    writer
        .put_setting_once("wal-regression", "before", "true", "test")
        .unwrap();
    println!("{READY}");
    io::stdout().flush().unwrap();
    let mut go = String::new();
    io::stdin().read_line(&mut go).unwrap();
    assert_eq!(go.trim_end(), "write");
    writer
        .put_setting_once("wal-regression", "after", "true", "test")
        .unwrap();
    drop(writer);
    #[cfg(target_os = "linux")]
    for fd in fs::read_dir("/proc/self/fd").unwrap() {
        if let Ok(link) = fs::read_link(fd.unwrap().path()) {
            let name = link.to_string_lossy();
            assert!(
                !name.starts_with(path.to_str().unwrap()) || !name.ends_with(" (deleted)"),
                "still holding a detached authority file: {name}"
            );
        }
    }
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn process(path: &Path, phase: &str) -> Command {
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.args(["--exact", TEST, "--nocapture"])
        .env(DB, path)
        .env(PHASE, phase);
    cmd
}

#[test]
fn unlinked_wal_survives_restart() {
    if let Some(path) = env::var_os(DB) {
        worker(Path::new(&path));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let writer = Writer::create_file(&db).unwrap();
    writer
        .connection()
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0))
        .unwrap();
    drop(writer);

    let mut herder = Running(
        process(&db, "write")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = BufReader::new(herder.0.stdout.take().unwrap());
    let mut lines = stdout.lines();
    assert!(
        lines.by_ref().any(|line| line.unwrap().ends_with(READY)),
        "writer did not start"
    );
    let competing = process(&db, "competing").output().unwrap();
    fs::remove_file(dir.path().join("state.db-wal")).unwrap();
    herder
        .0
        .stdin
        .take()
        .unwrap()
        .write_all(b"write\n")
        .unwrap();
    assert!(
        herder.0.wait().unwrap().success(),
        "write after unlink failed"
    );

    let restarted = process(&db, "restart").output().unwrap();
    assert!(
        restarted.status.success(),
        "restart failed:\n{}\n{}",
        String::from_utf8_lossy(&restarted.stdout),
        String::from_utf8_lossy(&restarted.stderr)
    );
    assert!(
        competing.status.success(),
        "concurrent-process check failed:\n{}\n{}",
        String::from_utf8_lossy(&competing.stdout),
        String::from_utf8_lossy(&competing.stderr)
    );
    let snapshots: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("authority-rescue-")
        })
        .collect();
    assert_eq!(snapshots.len(), 1, "one snapshot for the detachment");
    let saved = Writer::open_read_only(&snapshots[0].join("state.db")).unwrap();
    assert_eq!(
        saved
            .get_setting("wal-regression", "after")
            .unwrap()
            .as_deref(),
        Some("true")
    );
}
