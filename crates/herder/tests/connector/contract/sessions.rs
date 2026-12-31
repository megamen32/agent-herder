#[test]
#[ignore = "requires separately built HERDER_COMPAT_BINARY"]
fn quota_transport_error_and_timeout_allow_create_and_deliver() {
    use std::net::TcpListener;
    for (stall, reason) in [(false, "provider_unreachable"), (true, "timeout")] {
        let f = Fixture::new();
        let profile = codex_fixture_profile(&f, "fake-thread");
        fs::write(&f.profile, profile.to_string()).unwrap();
        let proxy = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = proxy.local_addr().unwrap();
        let (done, stop) = std::sync::mpsc::channel::<()>();
        proxy.set_nonblocking(true).unwrap();
        let listener = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            loop {
                if let Ok((socket, _)) = proxy.accept() {
                    if stall {
                        let _ = stop.recv_timeout(std::time::Duration::from_secs(4));
                    }
                    drop(socket);
                    return true;
                }
                if started.elapsed().as_secs() >= 5 {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        let mut c = Client::open_configured(&f, None, None, Some(address));
        let quotas = c.call("discover_model_quotas", json!({}), false);
        drop(done);
        assert!(
            listener.join().unwrap(),
            "usage request did not reach the loopback fixture"
        );
        let mm = quotas["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["provider"] == "minimax")
            .unwrap();
        assert_eq!(mm["state"], "unknown");
        assert_eq!(mm["error_class"], reason);
        let session = c.create("codex-test", "create-after-quota");
        let task=c.call("deliver_message",json!({"session_ref":session,"mode":"start","request_key":"deliver-after-quota","message":"continue"}),false);
        let receipt = c.call(
            "compat_task",
            json!({"action":"get","task_ref":task["task_ref"]}),
            false,
        );
        assert_eq!(
            receipt["result"]["structuredContent"]["outcome"],
            "confirmed"
        );
    }
}

#[test]
#[ignore = "requires separately built HERDER_COMPAT_BINARY"]
fn claude_stdio_connector_contract() {
    let a = Fixture::new();
    let mut profile = codex_fixture_profile(&a, "fake-thread");
    profile["owner"]["codex_metadata_inventory"] = json!(true);
    fs::write(&a.profile, profile.to_string()).unwrap();
    // This Codex app chat exists only in the index. The app-server fixture
    // reports no loaded threads and cannot read it, and there is no rollout.
    Connection::open(a.root.join("state_5.sqlite"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE threads(id TEXT PRIMARY KEY, archived INTEGER, cwd TEXT, updated_at INTEGER, source TEXT);
             INSERT INTO threads VALUES ('inventory-only',0,'/fixture',10,'vscode'),
                                        ('exec-only',0,'/fixture',11,'exec'),
                                        ('subagent-only',0,'/fixture',12,'subAgentThreadSpawn');",
        )
        .unwrap();
    let log = std::env::var_os("HERDER_CONNECTOR_TRANSCRIPT").map(|p| File::create(p).unwrap());
    let mut client = Client::open(&a, log);
    let listing = client.request("tools/list", json!({}));
    let tools = listing["tools"].as_array().unwrap();
    let expected: BTreeSet<_> = herder::mcp::catalog::TOOL_NAMES
        .iter()
        .copied()
        .chain(["compat_task"])
        .collect();
    let mut names = BTreeSet::new();
    for tool in tools {
        assert!(names.insert(tool["name"].as_str().unwrap()));
        assert_eq!(tool["inputSchema"]["type"], "object");
        jsonschema::validator_for(&tool["inputSchema"]).unwrap();
    }
    assert_eq!(names, expected);
    let nodes = client.call("discover_nodes", json!({}), false);
    assert_eq!(nodes["nodes"][0]["node_ref"], "local");
    let inventory = client.call(
        "session_inventory",
        json!({"node_ref":"local","instance_ref":"codex-test"}),
        false,
    );
    let inventory_only = inventory["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|session| session["native_session_id"] == "inventory-only")
        .expect("owner inventory chat");
    assert!(inventory_only.get("session_ref").is_none());
    let list = client.call("session_list", json!({"instance_ref":"codex-test"}), false);
    let sessions = list["sessions"].as_array().unwrap();
    let owner = sessions
        .iter()
        .find(|session| session["id"] == "inventory-only")
        .expect("metadata chat should self-register");
    assert!(owner["session_ref"].as_str().is_some());
    assert!(!sessions.iter().any(|session| session["id"] == "exec-only"));
    assert!(!sessions.iter().any(|session| session["id"] == "subagent-only"));
    let db = Connection::open(&a.db).unwrap();
    let counts = || {
        db.query_row("SELECT (SELECT count(*) FROM tasks),(SELECT count(*) FROM intents),(SELECT count(*) FROM session_bindings)", [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?))).unwrap()
    };
    let before = counts();
    let denied = client.call(
        "deliver_message",
        json!({"mode":"queue","session_ref":"missing",
        "message":"never send","request_key":"missing"}),
        true,
    );
    assert_eq!(
        denied,
        json!({"code":"session_grant_required","effect":"none"})
    );
    assert_eq!(counts(), before);
    assert!(!a.root.join("sent").exists());
    let quotas = client.call("discover_model_quotas", json!({}), false);
    assert!(
        quotas["providers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|q| q["state"] == "unknown")
    );
    let own = client.create("codex-test", "a-create");
    let list = client.call("session_list", json!({}), false);
    assert!(
        list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == "fake-thread" && session["session_ref"] == own)
    );
    assert_eq!(
        client.messages(&own, false)["page"]["messages"][0]["text"],
        "unique test prompt"
    );
    let deliver = |client: &mut Client, key: &str, explicit: Option<&str>| {
        let mut args = json!({"session_ref":own,"message":"edit","mode":"start","request_key":key});
        if let Some(effort) = explicit {
            args["settings"] = json!({"reasoningEffort":effort});
        }
        let handle = client.call("deliver_message", args, false);
        let task = client.call(
            "compat_task",
            json!({"action":"get","task_ref":handle["task_ref"]}),
            false,
        );
        assert_eq!(
            task["result"]["structuredContent"]["outcome"], "confirmed",
            "{task}"
        );
        assert_eq!(
            handle["settingsDecision"],
            task["result"]["structuredContent"]["settingsDecision"]
        );
        handle["settingsDecision"].clone()
    };
    let decision = deliver(&mut client, "after-create", None);
    assert_eq!(decision["reasoningEffort"], "low", "{decision}");
    assert_eq!(decision["effortReason"], "session-current");
    assert_eq!(decision["tierReason"], "session-current");
    assert_eq!(
        deliver(&mut client, "explicit", Some("medium"))["reasoningEffort"],
        "medium"
    );
    assert_eq!(
        deliver(&mut client, "after-explicit", None)["reasoningEffort"],
        "medium"
    );
    let settings = |effort: &str| {
        json!({"session_ref":own,
        "settings":{"model":"fixture","reasoningEffort":effort,"serviceTier":"normal"}})
    };
    let updated = client.call("session_set_settings", settings("low"), false);
    assert_eq!(updated["message"], "applies from the next turn");
    assert_eq!(updated["observed"], settings("low")["settings"]);
    let rejected = client.call("session_set_settings", settings("extreme"), true);
    assert_eq!(rejected["code"], "unsupported_effort");
    assert_eq!(rejected["field"], "reasoningEffort");
    assert_eq!(rejected["model"], "fixture");
    assert_eq!(rejected["allowed"], json!(["low", "medium"]));
    let rejected_tier = client.call(
        "session_set_settings",
        json!({"session_ref":own,
        "settings":{"model":"fixture","serviceTier":"fast"}}),
        true,
    );
    assert_eq!(rejected_tier["code"], "unsupported_service_tier");
    assert_eq!(rejected_tier["field"], "serviceTier");
    assert_eq!(rejected_tier["model"], "fixture");
    assert_eq!(rejected_tier["allowed"], json!(["normal"]));
    let trace = fs::read_to_string(a.root.join("native-trace")).unwrap();
    assert_eq!(trace.lines().filter(|m| *m == "turn/start").count(), 4);
    assert_eq!(
        trace
            .lines()
            .filter(|m| *m == "thread/settings/update")
            .count(),
        1
    );
    let decision = deliver(&mut client, "after-set", None);
    assert_eq!(decision["reasoningEffort"], "low");
    assert_eq!(decision["tierReason"], "session-current");
    assert_eq!(
        fs::read_to_string(a.root.join("turn-efforts")).unwrap(),
        "low\nlow\nmedium\nmedium\nlow\n"
    );
    // An out-of-band native change wins over the previous delivery receipt.
    fs::write(
        a.root.join("native-defaults.json"),
        r#"{"model":"fixture","reasoningEffort":"high","serviceTier":"priority"}"#,
    )
    .unwrap();
    let decision = deliver(&mut client, "external-native-change", None);
    assert_eq!(decision["reasoningEffort"], "high");
    assert_eq!(decision["serviceTier"], "fast");
    assert_eq!(decision["modelReason"], "session-current");
    drop(client);

    // Two real principals in the same authority database. B must positively read
    // the exact binding that A will subsequently try, ruling out an absent target.
    let mut b = Fixture::new();
    b.profile = a.root.join("profile-b.json");
    fs::copy(&a.profile, &b.profile).unwrap();
    let mut profile = codex_fixture_profile(&b, "foreign-thread");
    profile["database"] = json!(a.db);
    profile["gate"] = json!(a.gate);
    profile["owner"]["principal"] = json!("other-owner");
    fs::write(&b.profile, profile.to_string()).unwrap();
    let mut other = Client::open(&b, None);
    let foreign = other.create("codex-test", "b-create");
    assert_ne!(own, foreign);
    assert_eq!(
        other.messages(&foreign, false)["page"]["messages"][0]["text"],
        "unique test prompt"
    );
    drop(other);
    let mut client = Client::open(&a, None);
    assert_eq!(
        client.messages(&own, false)["page"]["messages"][0]["text"],
        "unique test prompt"
    );
    let denied = client.messages(&foreign, true);
    assert_eq!(denied["code"], "unauthorized");
    assert_eq!(denied["effect"], "none");
}
