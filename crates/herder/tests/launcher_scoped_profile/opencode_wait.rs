use super::*;

#[test]
fn native_opencode_wait_and_resume_respect_synthetic_capability() {
    use serde_json::json;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let f = Fixture::new_in(&std::env::temp_dir());
    let (_server, mut owner, session_ref) = start_opencode_fixture(&f);
    let wait = call_opencode_fixture(
        &mut owner.0,
        "wait_register",
        json!({"session_ref":session_ref,
        "request_key":"wait-fixture","kind":{"kind":"timer","delay_ms":1500},"wake_message":"continue once"}),
    );
    assert_eq!(wait["status"], "armed", "{wait}");

    let path = f.root.join("wake-submissions");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !path.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(30));
    }
    // Let the driver sweep again to catch a repeated handoff.
    thread::sleep(Duration::from_millis(2100));
    let submissions = fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(submissions, "ses_Interrupted synthetic-queue\n");

    let resume_key = format!("compat-resume:v1:{}", "a".repeat(64));
    let receipt_args = json!({"session_ref":session_ref,"request_key":resume_key});
    let send_args = json!({"session_ref":session_ref,"request_key":resume_key,
        "mode":"queue","message":"resume after interruption"});
    let projection = call_opencode_fixture(&mut owner.0, "deliver_receipt", receipt_args.clone());
    let mut receipt = projection.clone();
    if projection["automatic_continuation"] == true {
        call_opencode_fixture(&mut owner.0, "deliver_message", send_args.clone());
        receipt = call_opencode_fixture(&mut owner.0, "deliver_receipt", receipt_args.clone());
        for _ in 0..3 {
            if receipt["state"] == "confirmed" {
                break;
            }
            opencode_fixture_rpc(
                &mut owner.0,
                "tasks/get",
                json!({"taskId":receipt["task_ref"]}),
            );
            receipt = call_opencode_fixture(&mut owner.0, "deliver_receipt", receipt_args.clone());
        }
        call_opencode_fixture(&mut owner.0, "deliver_message", send_args);
    }
    let late_wait = json!({"session_ref":session_ref,
        "request_key":"late-wait","kind":{"kind":"timer","delay_ms":60000},"wake_message":"later"});
    let armed = call_opencode_fixture(&mut owner.0, "wait_register", late_wait.clone());
    assert_eq!(armed["status"], "armed", "{armed}");
    stop_opencode_fixture_owner(owner);

    fs::write(f.root.join("no-synthetic"), "").unwrap();
    let mut owner = FixtureChild(launch_recovery_owner_with_config(&f, Some(&f.config)));
    let repeated = call_opencode_fixture(&mut owner.0, "wait_register", late_wait.clone());
    let mut fresh_wait = late_wait;
    fresh_wait["request_key"] = json!("fresh-wait");
    let fresh = call_opencode_fixture(&mut owner.0, "wait_register", fresh_wait);
    let retained = call_opencode_fixture(&mut owner.0, "deliver_receipt", receipt_args.clone());
    let mut new_receipt = receipt_args;
    new_receipt["request_key"] = json!(format!("compat-resume:v1:{}", "b".repeat(64)));
    let unsupported = call_opencode_fixture(&mut owner.0, "deliver_receipt", new_receipt);
    let sends = fs::read_to_string(f.root.join("native-sends")).unwrap_or_default();
    let resume_sends = sends.lines().filter(|key| *key == resume_key).count();
    println!(
        "P1 capable={}; resume={}; synthetic_submissions={resume_sends}; route_lost={}; retained={}",
        projection["automatic_continuation"].as_bool().map_or_else(
            || projection["code"].as_str().unwrap_or("missing").to_owned(),
            |v| v.to_string()
        ),
        receipt["state"].as_str().unwrap_or("none"),
        unsupported["automatic_continuation"].as_bool().map_or_else(
            || unsupported["code"].as_str().unwrap_or("missing").to_owned(),
            |v| v.to_string()
        ),
        retained["state"].as_str().unwrap_or("none")
    );
    println!(
        "P2 repeated={}; fresh={}",
        repeated["code"]
            .as_str()
            .or(repeated["status"].as_str())
            .unwrap(),
        fresh["code"].as_str().unwrap()
    );
    assert_eq!(projection["automatic_continuation"], true, "{projection}");
    assert_eq!(receipt["state"], "confirmed", "{receipt}");
    assert_eq!(resume_sends, 1);
    assert_eq!(retained["state"], "confirmed", "{retained}");
    assert_eq!(
        unsupported["automatic_continuation"], false,
        "{unsupported}"
    );
    assert_eq!(
        repeated["code"], "automatic_continuation_unsupported",
        "{repeated}"
    );
    assert_eq!(repeated, fresh);
    assert_eq!(fs::read_to_string(path).unwrap(), submissions);
    stop_opencode_fixture_owner(owner);
}

#[test]
fn native_opencode_route_loss_fails_armed_wait_and_unblocks_session() {
    use serde_json::json;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let f = Fixture::new_in(&std::env::temp_dir());
    let (_server, mut owner, session_ref) = start_opencode_fixture(&f);
    let args = json!({"session_ref":session_ref,"request_key":"missing-route-wait",
        "kind":{"kind":"timer","delay_ms":600000},"wake_message":"continue later"});
    let armed = call_opencode_fixture(&mut owner.0, "wait_register", args);
    assert_eq!(armed["status"], "armed", "{armed}");
    stop_opencode_fixture_owner(owner);
    fs::write(f.root.join("no-synthetic"), "").unwrap();
    let mut owner = FixtureChild(launch_recovery_owner_with_config(&f, Some(&f.config)));
    let deadline = Instant::now() + Duration::from_secs(8);
    let state = loop {
        let state = call_opencode_fixture(
            &mut owner.0,
            "automation_get",
            json!({"rule_ref":armed["rule_ref"]}),
        );
        if state["wait"]["detail"] == "automatic_continuation_unsupported"
            || Instant::now() >= deadline
        {
            break state;
        }
        thread::sleep(Duration::from_millis(50));
    };
    let status = call_opencode_fixture(
        &mut owner.0,
        "automation_wait_status",
        json!({"harness":"opencode","native_session_id":"ses_Interrupted","node_ref":"local"}),
    );
    println!(
        "F1 wait={}; reason={}; blocked={}",
        state["status"].as_str().unwrap_or("missing"),
        state["wait"]["detail"].as_str().unwrap_or("missing"),
        status["blocked"]
    );
    assert_eq!(state["status"], "failed", "{state}");
    assert_eq!(
        state["wait"]["detail"],
        "automatic_continuation_unsupported"
    );
    assert_eq!(status["blocked"], false, "{status}");
}

#[test]
fn native_opencode_route_loss_refreshes_registration_and_refuses_missing_post() {
    use serde_json::json;
    let f = Fixture::new_in(&std::env::temp_dir());
    let (_server, mut owner, session_ref) = start_opencode_fixture(&f);
    fs::write(f.root.join("no-synthetic-post"), "").unwrap();
    let key = format!("compat-resume:v1:{}", "c".repeat(64));
    let send = call_opencode_fixture(
        &mut owner.0,
        "deliver_message",
        json!({"session_ref":session_ref,"request_key":key,"mode":"queue","message":"continue"}),
    );
    let receipt = call_opencode_fixture(
        &mut owner.0,
        "deliver_receipt",
        json!({"session_ref":session_ref,"request_key":key}),
    );
    fs::write(f.root.join("no-synthetic"), "").unwrap();
    let wait = call_opencode_fixture(
        &mut owner.0,
        "wait_register",
        json!({
            "session_ref":session_ref,"request_key":"hot-route-loss",
            "kind":{"kind":"timer","delay_ms":600000},"wake_message":"continue later"
        }),
    );
    println!(
        "F2 missing_post={}; new_wait={}",
        receipt["state"].as_str().unwrap_or("missing"),
        wait["code"]
            .as_str()
            .or(wait["status"].as_str())
            .unwrap_or("missing")
    );
    assert_eq!(
        receipt["state"], "rejected",
        "send={send} receipt={receipt}"
    );
    assert_eq!(wait["code"], "automatic_continuation_unsupported", "{wait}");
    assert!(!f.root.join("native-sends").exists());
}

#[test]
fn native_opencode_route_loss_replays_confirmed_wait() {
    use serde_json::json;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let f = Fixture::new_in(&std::env::temp_dir());
    fs::write(f.root.join("confirm-waits"), "").unwrap();
    let (_server, mut owner, session_ref) = start_opencode_fixture(&f);
    let args = json!({"session_ref":session_ref,"request_key":"confirmed-wait",
        "kind":{"kind":"timer","delay_ms":1500},"wake_message":"continue once"});
    let armed = call_opencode_fixture(&mut owner.0, "wait_register", args.clone());
    assert_eq!(armed["status"], "armed", "{armed}");
    let deadline = Instant::now() + Duration::from_secs(12);
    let confirmed = loop {
        let state = call_opencode_fixture(
            &mut owner.0,
            "automation_get",
            json!({"rule_ref":armed["rule_ref"]}),
        );
        if state["status"] == "confirmed" || Instant::now() >= deadline {
            break state;
        }
        if state["wait"]["delivery_task"].is_string() {
            opencode_fixture_rpc(
                &mut owner.0,
                "tasks/get",
                json!({
                    "taskId":state["wait"]["delivery_task"]
                }),
            );
        }
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(confirmed["status"], "confirmed", "{confirmed}");
    stop_opencode_fixture_owner(owner);
    fs::write(f.root.join("no-synthetic"), "").unwrap();
    let mut owner = FixtureChild(launch_recovery_owner_with_config(&f, Some(&f.config)));
    let replay = call_opencode_fixture(&mut owner.0, "wait_register", args);
    println!(
        "F3 replay={}; same_rule={}; delivery={}",
        replay["code"]
            .as_str()
            .or(replay["status"].as_str())
            .unwrap_or("missing"),
        replay["rule_ref"] == confirmed["rule_ref"],
        replay["delivery_status"].as_str().unwrap_or("missing")
    );
    assert_eq!(replay["rule_ref"], confirmed["rule_ref"], "{replay}");
    assert_eq!(replay["wait"], confirmed["wait"]);
    assert_eq!(replay["status"], "confirmed");
    assert_eq!(replay["delivery_status"], "confirmed");
    assert_eq!(
        fs::read_to_string(f.root.join("wake-submissions"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

/// A loopback OpenCode and an owner profile that recovers its listed sessions.
fn start_opencode_recovery(f: &Fixture) -> FixtureChild {
    use serde_json::json;
    use std::io::{BufRead, BufReader};
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/opencode_recovery_listing.py");
    let mut server = FixtureChild(
        Command::new("/usr/bin/python3")
            .arg(script)
            .current_dir(&f.root)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut port = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    let activation = f.root.join("activation");
    let stops = f.root.join("stops");
    let requests = f.root.join("requests");
    fs::write(&stops, r#"{"version":1,"sessions":[]}"#).unwrap();
    fs::write(&requests, r#"{"version":1,"requests":[]}"#).unwrap();
    fs::write(
        f.root.join("session-autostart.json"),
        r#"{"version":8,"enabled":true,"sessions":[]}"#,
    )
    .unwrap();
    fs::write(&f.profile, json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
        "principal":"owner","node":"local","instance":"native-opencode","kind":"opencode",
        "executable":fs::canonicalize("/usr/bin/python3").unwrap(), "code_home":f.root, "cwd":f.root,
        "ahap_base_url":format!("http://127.0.0.1:{}", port.trim()),
        "opencode_recovery":{"autopilot_state_dir":f.root, "legacy_handoff":{
            "instance_wide":true,"activation_file":activation,"human_stops":stops,
            "unfinished_sessions":stops,"human_requests":requests,"choices":requests}}
    }}).to_string()).unwrap();
    server
}

#[test]
fn native_opencode_owner_leaves_a_failing_session_alone_after_its_last_work_ages() {
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let f = Fixture::new();
    fs::write(f.root.join("recovery-loop"), "").unwrap();
    let _server = start_opencode_recovery(&f);
    fs::write(f.root.join("activation"), "true").unwrap();
    // Each attempt touches the session, but its last work is five hours old.
    for (settings, expected) in [
        (r#"{"version":8,"enabled":true,"sessions":[]}"#, 0),
        (
            r#"{"version":8,"enabled":true,"sessions":[],"recoverWithinMinutes":600}"#,
            1,
        ),
    ] {
        fs::write(f.root.join("session-autostart.json"), settings).unwrap();
        let _ = fs::remove_file(f.root.join("history-read"));
        let mut owner = launch_recovery_owner(&f);
        let deadline = Instant::now() + Duration::from_secs(12);
        let reached = || match expected {
            0 => f.root.join("history-read").exists(),
            _ => f.root.join("native-sends").exists(),
        };
        while !reached() {
            assert!(
                owner.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "limit={settings}: {}",
                fs::read_to_string(f.root.join("owner-stderr.log")).unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(30));
        }
        // Leave time for the send that follows the history read.
        thread::sleep(Duration::from_secs(1));
        drop(owner.stdin.take());
        assert!(owner.wait().unwrap().success());
        let sends = fs::read_to_string(f.root.join("native-sends")).unwrap_or_default();
        assert_eq!(sends.lines().count(), expected, "{settings}");
    }
}

/// One start of the owner: it scans at once, then has a second to send. Returns all sends so far.
fn sends_after_owner_start(f: &Fixture) -> usize {
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let _ = fs::remove_file(f.root.join("history-read"));
    let mut owner = launch_recovery_owner(f);
    let deadline = Instant::now() + Duration::from_secs(12);
    while !f.root.join("history-read").exists() {
        assert!(
            owner.try_wait().unwrap().is_none() && Instant::now() < deadline,
            "{}",
            fs::read_to_string(f.root.join("owner-stderr.log")).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(30));
    }
    thread::sleep(Duration::from_millis(1500));
    drop(owner.stdin.take());
    assert!(owner.wait().unwrap().success());
    fs::read_to_string(f.root.join("native-sends"))
        .unwrap_or_default()
        .lines()
        .count()
}

#[test]
fn native_opencode_owner_gives_up_on_a_session_that_keeps_failing() {
    let f = Fixture::new();
    // The body OpenCode stored on 23 December, when herder sent four recoveries in 90 seconds.
    let no_account = r#"{"type":"provider.auth","status":401,
        "message":"OpenAI account pool has no usable account credential"}"#;
    fs::write(f.root.join("keeps-failing"), no_account).unwrap();
    let _server = start_opencode_recovery(&f);
    fs::write(f.root.join("activation"), "true").unwrap();
    assert_eq!(sends_after_owner_start(&f), 0, "no login: nothing to repeat");

    let outage = r#"{"type":"provider.internal","status":503}"#;
    fs::write(f.root.join("keeps-failing"), outage).unwrap();
    assert_eq!(sends_after_owner_start(&f), 1);
    assert_eq!(sends_after_owner_start(&f), 1, "the second attempt waits");
    let db = Connection::open(&f.db).unwrap();
    db.create_scalar_function(
        "herder_writer_version",
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |_| Ok(3),
    )
    .unwrap();
    for expected in [2, 3, 3] {
        db.execute(
            "UPDATE intents SET created_at=strftime('%Y-%m-%dT%H:%M:%SZ', created_at, '-15 minutes')
             WHERE request_key GLOB 'opencode-recovery:*'",
            [],
        )
        .unwrap();
        assert_eq!(sends_after_owner_start(&f), expected);
    }
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    fs::write(f.root.join("human-returned"), now.to_string()).unwrap();
    assert_eq!(sends_after_owner_start(&f), 4, "a person starts a new count");
}

#[test]
fn native_opencode_owner_discovers_and_recovers_an_unregistered_session_once() {
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let f = Fixture::new();
    let _server = start_opencode_recovery(&f);
    let activation = f.root.join("activation");
    let db = Connection::open(&f.db).unwrap();
    for restart in [false, true] {
        if restart {
            fs::write(f.root.join("restarted"), "").unwrap();
        }
        let mut owner = launch_recovery_owner(&f);
        if !restart {
            check_unmapped_recovery_fences(&mut owner, "opencode");
            fs::write(&activation, "true").unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let admitted: u32 = db.query_row(
                "SELECT COUNT(*) FROM intents i JOIN session_bindings b ON b.session_ref=i.target
                 WHERE b.native_session_id='ses_Interrupted' AND i.request_key GLOB 'opencode-recovery:*'
                 AND i.state IN ('admitted','confirmed') AND i.native_receipt IS NOT NULL", [], |r| r.get(0)
            ).unwrap();
            if admitted == 1 && (!restart || f.root.join("rechecked").exists()) {
                break;
            }
            assert!(
                owner.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "owner did not recover the listed OpenCode session (restart={restart}, admitted={admitted}): {}",
                fs::read_to_string(f.root.join("owner-stderr.log")).unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(30));
        }
        drop(owner.stdin.take());
        assert!(owner.wait().unwrap().success());
    }
    let sends = fs::read_to_string(f.root.join("native-sends")).unwrap();
    assert_eq!(sends.lines().count(), 1);
    assert!(sends.starts_with("opencode-recovery:"));
}
