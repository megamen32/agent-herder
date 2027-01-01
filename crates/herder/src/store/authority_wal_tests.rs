//! Real SQLite files and process lifetimes, without an owner's profile.
use crate::{application::scoped_stop::ScopedAuthority, store::{Writer, v4_fixture}};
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
            let authority = ScopedAuthority::new(path.into(), path.with_file_name("gate"), "v5-fixture".into()).unwrap();
            authority.enable_wal().unwrap();
            Writer::open_file(path).unwrap().insert_task("before", "owner", "queued", "now").unwrap();
            println!("before committed");
            std::io::stdout().flush().unwrap();
            let mut input = String::new();
            std::io::stdin().read_line(&mut input).unwrap();
            assert_eq!(input.trim(), "write");
            Writer::open_file(path).unwrap().insert_task("after", "owner", "queued", "now").unwrap();
            println!("after committed");
            std::io::stdout().flush().unwrap();
            input.clear();
            std::io::stdin().read_line(&mut input).unwrap();
        }
        "restart" => {
            let authority = ScopedAuthority::new(path.into(), path.with_file_name("gate"), "v5-fixture".into()).unwrap();
            authority.enable_wal().unwrap();
            let reader = authority.read_snapshot().unwrap();
            let actual: String = reader.connection().query_row(
                "SELECT coalesce(group_concat(task_id), '') FROM (SELECT task_id FROM tasks ORDER BY task_id)",
                [], |row| row.get(0),
            ).unwrap();
            assert_eq!(actual, "after,before", "commits disappeared on restart");
        }
        unexpected => panic!("unexpected child mode: {unexpected}"),
    }
}

fn child(path: &Path, mode: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", CHILD, "--ignored", "--nocapture", "--quiet"])
        .env(DB, path).env(MODE, mode);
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

    let mut owner = Running(child(&path, "owner").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap());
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
        restarted.status.success(), "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&restarted.stdout), String::from_utf8_lossy(&restarted.stderr),
    );
}
