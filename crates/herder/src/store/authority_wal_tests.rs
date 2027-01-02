//! Real SQLite files and process lifetimes, without an owner's profile.
use crate::{
    application::scoped_stop::ScopedAuthority,
    store::{v4_fixture, Writer},
};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
};

const CHILD: &str = "store::authority::wal::tests::authority_wal_child";
const DB: &str = "HERDER_TEST_AUTHORITY_WAL_DB";
const MODE: &str = "HERDER_TEST_AUTHORITY_WAL_MODE";

#[test]
#[ignore = "only run by the real-file test"]
fn authority_wal_child() {
    let path = std::env::var_os(DB).unwrap();
    let path = Path::new(&path);
    match std::env::var(MODE).unwrap().as_str() {
        "owner" => {
            let authority = ScopedAuthority::new(
                path.into(),
                path.with_file_name("gate"),
                "v5-fixture".into(),
            )
            .unwrap();
            authority.enable_wal().unwrap();
            Writer::open_file(path)
                .unwrap()
                .insert_task("before", "owner", "queued", "now")
                .unwrap();
            println!("before committed");
            std::io::stdout().flush().unwrap();
            let mut input = String::new();
            std::io::stdin().read_line(&mut input).unwrap();
            assert_eq!(input.trim(), "write");
            Writer::open_file(path)
                .unwrap()
                .insert_task("after", "owner", "queued", "now")
                .unwrap();
            println!("after committed");
            std::io::stdout().flush().unwrap();
            input.clear();
            std::io::stdin().read_line(&mut input).unwrap();
        }
        "restart" => {
            let authority = ScopedAuthority::new(
                path.into(),
                path.with_file_name("gate"),
                "v5-fixture".into(),
            )
            .unwrap();
            authority.enable_wal().unwrap();
            let reader = authority.read_snapshot().unwrap();
            let actual: String = reader.connection().query_row(
                "SELECT coalesce(group_concat(task_id), '') FROM (SELECT task_id FROM tasks ORDER BY task_id)",
                [], |row| row.get(0),
            ).unwrap();
            assert_eq!(actual, "after,before", "commits disappeared on restart");
        }
        "contender" => {
            assert!(
                Writer::open_read_only(path).is_ok(),
                "reads must stay available"
            );
            let error = Writer::open_file(path)
                .err()
                .expect("another process obtained a writer");
            assert!(
                error.to_string().contains("authority already has a writer"),
                "{error}"
            );
        }
        "legacy-close" => {
            // An unmodified SQLite user ignores the new lease and closes with
            // SQLite's default last-connection checkpoint behavior.
            let db = rusqlite::Connection::open(path).unwrap();
            let tasks: i32 = db
                .query_row("SELECT count(*) FROM tasks", [], |row| row.get(0))
                .unwrap();
            assert_eq!(tasks, 1);
            db.close().unwrap();
        }
        unexpected => panic!("unexpected child mode: {unexpected}"),
    }
}

fn child(path: &Path, mode: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", CHILD, "--ignored", "--nocapture", "--quiet"])
        .env(DB, path)
        .env(MODE, mode);
    command
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn committed(stdout: &mut impl BufRead, receipt: &str) {
    for line in stdout.lines() {
        if line.unwrap() == receipt {
            return;
        }
    }
    panic!("worker ended before reporting {receipt}");
}

#[test]
fn unlinked_wal_commits_survive_process_restart() {
    let (_temp, path, gate) = v4_fixture();
    drop(gate);

    let mut owner = Running(
        child(&path, "owner")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdout = BufReader::new(owner.0.stdout.take().unwrap());
    committed(&mut stdout, "before committed");
    let wal = path.with_file_name("state.db-wal");
    std::fs::remove_file(&wal).unwrap();
    writeln!(owner.0.stdin.as_mut().unwrap(), "write").unwrap();
    committed(&mut stdout, "after committed");
    owner.0.kill().unwrap();
    owner.0.wait().unwrap();

    let restarted = child(&path, "restart").output().unwrap();
    assert!(
        restarted.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&restarted.stdout),
        String::from_utf8_lossy(&restarted.stderr),
    );
}

#[cfg(target_os = "linux")]
fn has_deleted_wal(child: &Child) -> bool {
    std::fs::read_dir(format!("/proc/{}/fd", child.id()))
        .unwrap()
        .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
        .any(|target| target.to_string_lossy().ends_with("state.db-wal (deleted)"))
}
#[cfg(not(target_os = "linux"))]
fn has_deleted_wal(_: &Child) -> bool {
    false
}

#[test]
fn live_wal_is_protected_and_unlink_is_reported_without_another_request() {
    let (temp, path, gate) = v4_fixture();
    drop(gate);
    let mut owner = Running(
        child(&path, "owner")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdout = BufReader::new(owner.0.stdout.take().unwrap());
    committed(&mut stdout, "before committed");
    let wal = path.with_file_name("state.db-wal");

    for mode in ["contender", "legacy-close"] {
        let result = child(&path, mode).output().unwrap();
        assert!(
            result.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stdout)
        );
        assert!(wal.exists(), "{mode} removed the live WAL");
    }

    std::fs::remove_file(&wal).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let snapshots: Vec<_> = std::fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|file| {
                file.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("authority-rescue-")
            })
            .collect();
        if let [snapshot] = snapshots.as_slice()
            && !has_deleted_wal(&owner.0)
            && let Ok(reader) = Writer::open_read_only(snapshot)
            && let Ok(tasks) =
                reader
                    .connection()
                    .query_row("SELECT count(*) FROM tasks", [], |row| row.get::<_, i32>(0))
        {
            assert_eq!(
                tasks, 1,
                "the fresh file must contain the detached WAL commit"
            );
            assert!(wal.exists(), "the original WAL was not restored");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the rescue snapshot or WAL descriptor is not ready: {snapshots:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}
