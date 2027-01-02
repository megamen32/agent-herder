use super::*;

/// Kills the helper and the CLI of the turn recorded in this session row:
/// the CLI's own process group and, through its parent, the helper's group.
fn kill_turn(file: &Path) -> u64 {
    let row: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let cli = row["process"]["pid"].as_u64().unwrap() as i32;
    let out = Command::new("ps")
        .args(["-o", "ppid=", "-p", &cli.to_string()])
        .output()
        .unwrap();
    assert!(out.status.success(), "could not find parent of CLI {cli}: {out:?}");
    let helper: i32 = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap();
    for group in [helper, cli] {
        // Only kill a group headed by our fixture, never the caller's group.
        assert!(group > 1);
        assert_eq!(unsafe { libc::getpgid(group) }, group);
        assert_ne!(unsafe { libc::getpgrp() }, group);
    }
    for group in [helper, cli] {
        assert_eq!(
            unsafe { libc::kill(-group, libc::SIGKILL) },
            0,
            "could not kill fixture process group {group}: {}",
            std::io::Error::last_os_error()
        );
    }
    cli as u64
}

fn recorded_frames(session: &Path) -> u64 {
    fs::read_to_string(session.with_file_name("usage.jsonl"))
        .map_or(0, |text| text.matches('\n').count() as u64)
}

/// A kill under a living runner must not leave the turn unknown: the runner
/// follows the turn it started itself and resumes it. The same turn killed a
/// second time goes on too when it moved on in between (the resumed
/// generation answered); only a turn that dies at once without any new frame
/// again and again is failed after the limit.
#[test]
fn a_killed_turn_goes_on_under_a_living_runner() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("claude"), OWNED_CLI).unwrap();
    fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
    let mut rpc = owned_runner(root);
    let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
    let key = json!({"id":rpc("createSession", create)["id"]});
    let id = key["id"].as_str().unwrap().to_owned();
    let file = root.join("herder-workers").join(&id).join("session");
    let row = || serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap();
    let calls = || fs::read_to_string(root.join("calls")).unwrap_or_default();
    let mut send = |input: &str| {
        assert_eq!(
            rpc("sendMessage", json!({"id":key["id"],"options":{"message":"works","inputId":input}}))["ok"],
            true
        );
    };
    let begun = || {
        for _ in 0..500 {
            if root.join("begun").exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the CLI never began the turn");
    };
    // The turn is killed while the runner stays alive and nobody asks about
    // the session: only the runner's own following can bring it back.
    send("once");
    begun();
    let first_cli = kill_turn(&file);
    let mut ended = Value::Null;
    for _ in 0..2000 {
        ended = row();
        if ended["info"]["status"] != "running" {
            break;
        }
        assert!(
            calls().matches("--resume").count() <= 1,
            "the dead turn was resumed more than once: {}",
            calls()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(ended["info"]["status"], "idle");
    assert_eq!(ended["messages"].as_array().unwrap().last().unwrap()["text"], "done");
    assert_eq!(calls().matches("--resume").count(), 1, "{}", calls());
    // The same turn killed a second time goes on too when it moved on.
    fs::write(root.join("hold-resume"), "").unwrap();
    fs::remove_file(root.join("begun")).unwrap();
    send("twice");
    begun();
    // The session's second turn already resumes from its own start; the
    // resumed generation after the kill is told apart by its fresh pid.
    let killed = kill_turn(&file);
    assert_ne!(killed, first_cli, "a fresh turn must run its own CLI");
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    let progressed_pid = loop {
        let resumed = row();
        let pid = resumed["process"]["pid"].as_u64().unwrap_or(0);
        let watermark = resumed["resumedFrames"].as_u64();
        let made_progress = fs::read_to_string(file.with_file_name("usage.jsonl"))
            .is_ok_and(|trace| trace.lines().skip(watermark.unwrap_or(0) as usize).any(|line| {
                serde_json::from_str::<Value>(line)
                    .is_ok_and(|frame| frame["message"]["id"] == "test-progress")
            }));
        if pid != 0 && pid != killed && watermark.is_some() && made_progress {
            break pid;
        }
        assert!(std::time::Instant::now() < deadline, "the resumed turn never moved on");
        std::thread::sleep(Duration::from_millis(20));
    };
    // The trace proves the helper observed progress. Kill that generation,
    // then wait for its replacement before letting any generation finish.
    assert_eq!(kill_turn(&file), progressed_pid);
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    loop {
        let next = row();
        let pid = next["process"]["pid"].as_u64().unwrap_or(0);
        assert_eq!(next["info"]["status"], "running", "{next}");
        if pid != 0 && pid != progressed_pid {
            assert_eq!(next["resumedDeaths"], 0, "progress must reset the crash streak");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no replacement after killing {progressed_pid}");
        std::thread::sleep(Duration::from_millis(20));
    }
    fs::write(root.join("second-release"), "").unwrap();
    let mut status = Value::Null;
    for _ in 0..2000 {
        status = row()["info"]["status"].clone();
        if status != "running" {
            break;
        }
        assert!(
            calls().matches("--resume").count() <= 4,
            "the turn was restarted without moving on: {}",
            calls()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(status, "idle");
    assert_eq!(row()["messages"].as_array().unwrap().last().unwrap()["text"], "done");
    assert_eq!(calls().matches("--resume").count(), 4, "{}", calls());
}

/// A herder restart replaces the runner and cuts the turn with it. The turn
/// is resumed by the new runner, moves on (a new frame in the usage trace),
/// and is cut by a second replacement — and still ends idle with its answer:
/// one long turn survives every rollout, not only the first one.
#[test]
fn a_turn_cut_by_two_runner_replacements_ends_with_the_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("claude"), OWNED_CLI).unwrap();
    fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.join("resume-work"), "").unwrap();
    let mut rpc = owned_runner(root);
    let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
    let key = json!({"id":rpc("createSession", create)["id"]});
    let id = key["id"].as_str().unwrap().to_owned();
    let file = root.join("herder-workers").join(&id).join("session");
    let row = || serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap();
    let calls = || fs::read_to_string(root.join("calls")).unwrap_or_default();
    let frames = || recorded_frames(&file);
    assert_eq!(
        rpc("sendMessage", json!({"id":key["id"],"options":{"message":"works","inputId":"once"}}))["ok"],
        true
    );
    for _ in 0..500 {
        if root.join("begun").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // Replacement one cuts the turn and nobody asks about the session.
    drop(rpc);
    kill_turn(&file);
    let rpc = owned_runner(root);
    for _ in 0..1000 {
        if frames() > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(frames() > 0, "the resumed turn never moved on");
    assert_eq!(calls().matches("--resume").count(), 1, "{}", calls());
    // Replacement two cuts the resumed generation. The turn moved on since
    // the first resume, so the third runner resumes it again.
    drop(rpc);
    kill_turn(&file);
    fs::write(root.join("resume-release"), "").unwrap();
    let _rpc = owned_runner(root);
    let mut status = Value::Null;
    for _ in 0..2000 {
        status = row()["info"]["status"].clone();
        if status != "running" {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(status, "idle");
    assert_eq!(row()["messages"].as_array().unwrap().last().unwrap()["text"], "done");
    assert_eq!(calls().matches("--resume").count(), 2, "{}", calls());
    assert_eq!(calls().matches(&format!("--session-id {id}")).count(), 1);
}

/// A CLI that dies at once every time it is started, helper killed with it,
/// never moves on: the runner tries twice more and then fails the turn
/// instead of resuming it forever.
#[test]
fn a_cli_that_dies_at_once_each_time_ends_failed_after_the_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("claude"), OWNED_CLI).unwrap();
    fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.join("die-now"), "").unwrap();
    let mut rpc = owned_runner(root);
    let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
    let key = json!({"id":rpc("createSession", create)["id"]});
    let id = key["id"].as_str().unwrap().to_owned();
    assert_eq!(
        rpc("sendMessage", json!({"id":key["id"],"options":{"message":"loop","inputId":"loop"}}))["ok"],
        true
    );
    let mut status = Value::Null;
    for _ in 0..4500 {
        status = rpc("getSession", key.clone())["status"].clone();
        if status != "running" {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(status, "failed");
    let calls = fs::read_to_string(root.join("calls")).unwrap();
    assert_eq!(calls.matches("--resume").count(), 3, "{calls}");
    assert_eq!(calls.matches(&format!("--session-id {id}")).count(), 1);
}
