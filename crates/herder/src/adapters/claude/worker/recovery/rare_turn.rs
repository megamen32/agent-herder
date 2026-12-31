use super::*;
use std::{
    cell::Cell,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
};

const FIXTURE_DIR: &str = "HERDER_TEST_CRASH_BEFORE_TURN_STORE";

#[test]
fn crash_before_store_child() {
    let Some(dir) = env::var_os(FIXTURE_DIR) else {
        return;
    };
    let guard = lock(Path::new(&dir)).unwrap();
    guard.lock().unwrap();
    turn::run_with(turn::execute, Path::new(&dir), "dontAsk", None, |_, row| {
        assert_eq!(row["messages"][1]["text"], "fixture answer");
        unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
        unreachable!()
    })
    .unwrap();
}

#[test]
fn rare_turn_recovers_answer_after_helper_dies_before_store() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let cli = dir.join("fake-claude");
    fs::write(
        &cli,
        r#"#!/bin/sh
set -eu
cat >/dev/null
echo called >> calls
echo '{"type":"result","subtype":"success","result":"fixture answer"}'
"#,
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let id = uuid().unwrap();
    let turn = uuid().unwrap();
    let row = json!({
        "info":{"id":id,"cwd":dir,"model":"fixture","status":"running",
                "nativeLastTurn":{"turnId":turn,"status":"running"}},
        "turn":turn,"deadSince":1,
        "messages":[{"id":turn,"role":"user","text":"original prompt"}]
    });
    atomic(&dir.join("session"), &row).unwrap();
    let status = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            concat!(module_path!(), "::crash_before_store_child")
                .split_once("::")
                .unwrap()
                .1,
        ])
        .env(FIXTURE_DIR, dir)
        .env("HOME", dir)
        .env("CLAUDE_CONFIG_DIR", dir)
        .env("CLAUDE_BIN", &cli)
        .status()
        .unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    assert_eq!(read(dir).unwrap()["info"]["status"], "running");

    let guard = lock(dir).unwrap();
    guard.lock().unwrap();
    let attempted_restart = Cell::new(false);
    let recovered = reconcile_with(
        |_| None,
        dir,
        &guard,
        None,
        None,
        || {
            attempted_restart.set(true);
            Err(io::ErrorKind::NotFound.into())
        },
    )
    .unwrap();
    assert!(
        !attempted_restart.get(),
        "tried to replay a completed CLI turn"
    );
    assert_eq!(recovered["info"]["status"], "idle");
    assert_eq!(recovered["info"]["nativeLastTurn"]["turnId"], turn);
    assert_eq!(recovered["messages"].as_array().unwrap().len(), 2);
    assert_eq!(recovered["messages"][1]["text"], "fixture answer");
    assert_eq!(read(dir).unwrap(), recovered);
    assert_eq!(fs::read_to_string(dir.join("calls")).unwrap(), "called\n");
}
