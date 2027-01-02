#[test]
#[ignore = "requires separately built HERDER_COMPAT_BINARY"]
fn watchlist_stdio_owner_lifecycle_and_offline_peer() {
    let a = Fixture::new();
    fs::write(
        &a.profile,
        codex_fixture_profile(&a, "watch-thread").to_string(),
    )
    .unwrap();
    let mut c = Client::open(&a, None);
    c.create("codex-test", "watch-create");
    let dir = a.root.join("sessions");
    fs::create_dir(&dir).unwrap();
    let records = [
        json!({"type":"session_meta","payload":{"id":"watch-thread"}}),
        json!({"timestamp":"2026-11-01T00:00:00Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"Job finished"}]}}),
        json!({"timestamp":"2026-11-01T00:01:00Z","type":"event_msg","payload":{"type":"task_complete"}}),
    ];
    fs::write(
        dir.join("fixture.jsonl"),
        records.map(|v| v.to_string()).join("\n"),
    )
    .unwrap();
    let pin = json!({"sessionId":"watch-thread","goal":"Inspect result","note":"worker A"});
    let first = c.call("watch_pin", pin.clone(), false);
    assert_eq!(c.call("watch_pin", pin, false), first);
    let target = first["pins"][0]["target"].clone();
    let offline = json!({"hostId":"offline","harness":"codex","nativeSessionId":"away"});
    drop(c);
    let peer = Fixture::new();
    let mut remote = codex_fixture_profile(&peer, "away");
    remote["owner"]["node"] = json!("offline");
    fs::write(&peer.profile, remote.to_string()).unwrap();
    Client::open(&peer, None).create("codex-test", "remote-create");
    let peers = json!({"offline":[env!("CARGO_BIN_EXE_herder_native_stdio"),"--trusted-owner-profile",peer.profile]});
    let mut c = Client::open_with_peers(&a, None, Some(peers));
    c.call(
        "watch_pin",
        json!({"target":offline,"goal":"check remote worker"}),
        false,
    );
    // Host/harness knowledge is not ownership evidence. Only the exact locally
    // authorized session or a trusted configured peer route may be pinned.
    c.call(
        "watch_pin",
        json!({"target":{"hostId":"local","harness":"codex","nativeSessionId":"foreign-session"},"goal":"spoofed host match"}),
        true,
    );
    drop(c);
    let mut c = Client::open_with_peers(&a, None, Some(json!({"offline":["/bin/false"]})));
    let status = c.call("watch_status", json!({}), false);
    assert_eq!(
        status["counts"],
        json!({"completed":1,"owner_unreachable":1}),
        "{status}"
    );
    assert_eq!(status["pins"][0]["finishedUnreported"], true);
    assert_eq!(status["pins"][0]["lastResult"]["assistant"], "Job finished");
    assert_eq!(
        status["pins"][0]["target"]["nativeSessionId"],
        "watch-thread"
    );
    assert_eq!(status["pins"][0]["lastActivityAt"], 1793491260000_i64);
    assert_eq!(status["attention"], json!([0]));
    assert!(!a.root.join(".agent-herder/transcripts").exists());
    c.call("watch_mark_reported", json!({"targets":[target]}), false);
    assert_eq!(
        c.call("watch_status", json!({}), false)["attention"],
        json!([])
    );
    assert_eq!(
        c.call("watch_list", json!({"list":"elsewhere"}), false)["pins"],
        json!([])
    );
    drop(c);
    let mut b = Fixture::new();
    b.profile = a.root.join("watch-other.json");
    let mut profile = codex_fixture_profile(&b, "other-thread");
    profile["database"] = json!(a.db);
    profile["gate"] = json!(a.gate);
    profile["owner"]["principal"] = json!("owner-b");
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&b.profile).unwrap();
    serde_json::to_writer(file, &profile).unwrap();
    let mut other = Client::open(&b, None);
    assert_eq!(
        other.call("watch_list", json!({}), false)["pins"],
        json!([])
    );
    other.call("watch_pin", json!({"target":target,"goal":"foreign"}), true);
    other.call("watch_unpin", json!({"target":target}), false);
    other.call("watch_mark_reported", json!({}), false);
    drop(other);
    let mut c = Client::open(&a, None);
    let pins = c.call("watch_list", json!({}), false);
    assert_eq!(pins["pins"].as_array().unwrap().len(), 2);
    assert!(pins["pins"][1]["lastReportedAt"].is_null());
    c.call("watch_unpin", json!({"target":target}), false);
    assert_eq!(
        c.call("watch_unpin", json!({"target":offline}), false)["pins"],
        json!([])
    );
}

#[test]
#[ignore = "requires a built herder-compat binary"]
fn watch_automatically_tracks_children_of_the_trusted_caller() {
    let fixture = Fixture::new();
    let configure = |child: &str, caller: Option<&str>| {
        let mut profile = codex_fixture_profile(&fixture, child);
        if let Some(caller) = caller {
            profile["owner"]["caller_session"] =
                json!({"hostId":"local","harness":"codex","nativeSessionId":caller});
        }
        fs::write(&fixture.profile, profile.to_string()).unwrap();
    };
    for parent in ["parent-a", "parent-b"] {
        configure(parent, None);
        Client::open(&fixture, None).create("codex-test", parent);
    }
    for child in ["child-one", "child-two"] {
        configure(child, Some("parent-a"));
        Client::open(&fixture, None).create("codex-test", child);
    }
    configure("child-two", Some("parent-a"));
    let mut parent_a = Client::open(&fixture, None);
    let status = parent_a.call("watch_status", json!({}), false);
    let ids: BTreeSet<_> = status["pins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["target"]["nativeSessionId"].as_str().unwrap())
        .collect();
    assert_eq!(ids, BTreeSet::from(["child-one", "child-two"]), "{status}");
    parent_a.call("watch_mark_reported", json!({}), false);
    let listed = parent_a.call("session_list", json!({"scope":"mine"}), false);
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 2, "{listed}");
    drop(parent_a);

    configure("child-two", Some("parent-b"));
    let mut parent_b = Client::open(&fixture, None);
    assert_eq!(
        parent_b.call("watch_status", json!({}), false)["pins"],
        json!([])
    );
    assert_eq!(
        parent_b.call("session_list", json!({}), false)["sessions"],
        json!([])
    );
    let all = parent_b.call("session_list", json!({"scope":"all"}), false);
    assert_eq!(all["sessions"].as_array().unwrap().len(), 4, "{all}");
}

#[test]
#[ignore = "requires two explicitly selected local rollouts and an isolated native Codex executable"]
fn watchlist_read_only_rollout_example() {
    real_rollout_status("completed");
}

#[test]
#[ignore = "requires four explicitly selected failed Codex rollouts"]
fn watchlist_failed_rollout_example() {
    real_rollout_status("failed");
}

fn real_rollout_status(expected: &str) {
    use std::path::PathBuf;
    let paths: Vec<PathBuf> =
        serde_json::from_str(&std::env::var("HERDER_WATCH_EXAMPLE_FILES").unwrap()).unwrap();
    assert!((2..=4).contains(&paths.len()));
    let f = Fixture::new();
    let exe = std::env::var("HERDER_TEST_CODEX_BIN").unwrap();
    let host = std::env::var("HERDER_WATCH_EXAMPLE_HOST").unwrap();
    let profile = json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{"kind":"codex","principal":"watch-example","node":host,"instance":"local-snapshot","executable":exe,"code_home":f.root,"cwd":f.root}});
    fs::write(&f.profile, profile.to_string()).unwrap();
    let mut ids = Vec::new();
    for path in paths {
        let name = path.file_name().unwrap().to_str().unwrap();
        let date = name
            .strip_prefix("rollout-")
            .unwrap()
            .get(..10)
            .unwrap()
            .replace('-', "/");
        let directory = f.root.join("sessions").join(date);
        fs::create_dir_all(&directory).unwrap();
        let snapshot = directory.join(name);
        fs::copy(&path, &snapshot).unwrap();
        let first = BufReader::new(File::open(snapshot).unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap();
        let record: Value = serde_json::from_str(&first).unwrap();
        ids.push(record["payload"]["id"].as_str().unwrap().to_owned());
    }
    let mut c = Client::open(&f, None);
    for (i, id) in ids.iter().enumerate() {
        c.call("session_register",json!({"instance_ref":"local-snapshot","native_session_id":id,"request_key":format!("example-{i}")}),false);
        c.call("watch_pin",json!({"sessionId":id,"goal":"Review local session","note":"Read-only rollout snapshot"}),false);
    }
    let status = c.call("watch_status", json!({}), false);
    for row in status["pins"].as_array().unwrap() {
        if row["state"] == "unknown" {
            eprintln!(
                "snapshot {}: {}",
                row["target"]["nativeSessionId"], row["observationError"]
            );
        }
    }
    assert_eq!(
        status["counts"][expected],
        ids.len(),
        "observed counts: {}",
        status["counts"]
    );
    if expected == "failed" {
        for row in status["pins"].as_array().unwrap() {
            assert_eq!(row["failure"]["cause"], "model_unavailable");
            assert_eq!(row["failure"]["class"], "http_connection_failed");
        }
        let session = c.call("session_status", json!({"session_ref":ids[0]}), false);
        assert_eq!(session["failure"], status["pins"][0]["failure"]);
        assert_eq!(session["status"], "failed");
        if std::env::var_os("HERDER_WATCH_EXAMPLE_OCX_HOME").is_some() {
            assert_eq!(session["interfaceQuota"]["interface"], "ocx");
            assert!(
                session["interfaceQuota"]["observed_accounts"]
                    .as_array()
                    .is_some_and(|r| !r.is_empty())
            );
            let output =
                std::path::PathBuf::from(std::env::var("HERDER_WATCH_EXAMPLE_OUTPUT").unwrap())
                    .with_file_name("ocx-interface.json");
            fs::write(
                output,
                serde_json::to_vec_pretty(&session["interfaceQuota"]).unwrap(),
            )
            .unwrap();
        }
        let quotas = c.call("discover_model_quotas", json!({}), false);
        assert_eq!(quotas["providers"].as_array().unwrap().len(), 3);
        assert_eq!(status["quotas"]["codex"]["state"], "unknown");
    }
    fs::write(
        std::env::var("HERDER_WATCH_EXAMPLE_OUTPUT").unwrap(),
        serde_json::to_vec_pretty(&status).unwrap(),
    )
    .unwrap();
}
