//! Real files and a process restart, without adapters or live owner profiles.
use super::{Writer, authority};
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
    let identity = fs::symlink_metadata(path).unwrap();
    authority::register(path, (identity.dev(), identity.ino())).unwrap();
    if env::var(PHASE).unwrap() == "restart" {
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
    write(path, "before");
    println!("{READY}");
    io::stdout().flush().unwrap();
    let mut go = String::new();
    io::stdin().read_line(&mut go).unwrap();
    assert_eq!(go.trim_end(), "write");
    write(path, "after");
}

fn write(path: &Path, key: &str) {
    Writer::open_file(path)
        .unwrap()
        .put_setting_once("wal-regression", key, "true", "test")
        .unwrap();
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
    assert!(lines.by_ref().any(|line| line.unwrap() == READY), "writer did not start");
    fs::remove_file(dir.path().join("state.db-wal")).unwrap();
    herder.0.stdin.take().unwrap().write_all(b"write\n").unwrap();
    assert!(herder.0.wait().unwrap().success(), "write after unlink failed");

    let restarted = process(&db, "restart").output().unwrap();
    assert!(
        restarted.status.success(),
        "restart failed:\n{}\n{}",
        String::from_utf8_lossy(&restarted.stdout),
        String::from_utf8_lossy(&restarted.stderr)
    );
}
