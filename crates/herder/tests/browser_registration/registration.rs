use super::*;

#[test]
fn native_owner_single_and_mixed_multi_route_to_the_profile_selected_runner() {
    let fixture = Fixture::new();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let address = socket.local_addr().unwrap();
    let binding = |kind: &str| {
        json!({
            "AHAP_BROWSER_TRANSPORT":"direct-cdp",
            "AHAP_BROWSER_CDP_WS_URL":format!("ws://{address}/devtools/browser/fixture"),
            "AHAP_BROWSER_CDP_CONTEXT_ID":format!("{kind}-context"),
            "AHAP_BROWSER_CDP_TARGET_ID":format!("{kind}-target"),
            "AHAP_BROWSER_ACCOUNT_SCOPE":"a".repeat(64),
        })
    };
    let mut native = Vec::new();
    for (kind, binary) in [
        ("chatgpt", env!("CARGO_BIN_EXE_herder_native_stdio")),
        ("zai", env!("CARGO_BIN_EXE_herder-browser")),
    ] {
        let instance = format!("{kind}-rust");
        let path = fixture.native_profile(kind, &instance, Path::new(binary), binding(kind));
        let mut client = Wire::open(&path);
        let instances = client.call("discover_instances", json!({}));
        let rows = content(&instances)["instances"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["instance_ref"], instance);
        assert_eq!(rows[0]["node_ref"], "browser-node");
        assert_eq!(rows[0]["harness"], kind);
        assert_eq!(rows[0]["capabilities"]["nativeProtocol"], "direct-cdp");
        expect_error(&client.call("session_messages", json!({"session_ref":"unregistered"})));
        native.push(path);
    }
    let mut legacy_env = binding("legacy");
    legacy_env["AHAP_BROWSER_PAGE_ID"] = json!("1");
    let legacy = fixture.write_profile(
        "chatgpt",
        "legacy",
        &fs::canonicalize("/usr/bin/python3").unwrap(),
        Some(&fixture.script),
        legacy_env,
    );
    let mut multi = Wire::open_many(&[&native[0], &legacy, &native[1]]);
    let instances = multi.call("discover_instances", json!({"node_ref":"browser-node"}));
    let rows = content(&instances)["instances"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for row in rows {
        match row["instance_ref"].as_str().unwrap() {
            "chatgpt-rust" | "zai-rust" => {
                assert_eq!(row["capabilities"]["nativeProtocol"], "direct-cdp")
            }
            "legacy" => assert!(row["capabilities"].get("nativeProtocol").is_none()),
            other => panic!("unexpected instance {other}"),
        }
    }
    let registered = multi.call(
        "session_register",
        json!({"instance_ref":"legacy",
        "native_session_id":"existing-native","request_key":"legacy-owner-proof"}),
    );
    let session = &content(&registered)["session_ref"];
    let messages = multi.call("session_messages", json!({"session_ref":session}));
    assert_eq!(content(&messages)["page"]["messages"], json!([]));
    assert_eq!(
        fixture.native_calls("getSessionMessages")[0]["profile"],
        "1"
    );
    assert_eq!(fixture.binding_count(), 1);
    // Discovery and refused reads must not even open a CDP connection.
    assert_eq!(
        socket.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

fn registration(provider: &str) {
    let fixture = Fixture::new();
    let profile = fixture.profile(provider, "profile-a");
    let other_profile = fixture.profile(provider, "profile-b");
    let workspace = json!({"node_ref":"worker-node","path":"/work/project-a","project_ref":"project-a","purpose":"review"});
    let args = json!({"instance_ref":"profile-a","native_session_id":"existing-native","workspace":workspace,"request_key":"register-once"});
    let mut client = Wire::open(&profile);
    let registered = client.call("session_register", args.clone());
    let session = content(&registered)["session_ref"]
        .as_str()
        .expect("registered session_ref")
        .to_owned();
    assert!(fixture.native_calls("createSession").is_empty());
    assert!(fixture.native_calls("sendMessage").is_empty());
    assert_eq!(fixture.binding_count(), 1);

    let duplicate = client.call("session_register", args.clone());
    assert_eq!(content(&duplicate)["session_ref"], session);
    let mut conflict_args = args.clone();
    conflict_args["native_session_id"] = json!("different-native");
    expect_error(&client.call("session_register", conflict_args));
    assert_eq!(fixture.binding_count(), 1);

    let unbound = client.call("session_context", json!({}));
    assert_eq!(
        unbound["result"]["structuredContent"]["code"], "self_binding_required",
        "{unbound}"
    );
    let context = client.call("session_context", json!({"session_ref":session}));
    assert_eq!(content(&context)["session_ref"], session);
    assert_eq!(
        content(&context)["address"]["native_session_id"],
        "existing-native"
    );
    assert_eq!(
        content(&context)["address"]["instance"]["instance_id"],
        "profile-a"
    );
    assert_eq!(content(&context)["workspace"], workspace);
    assert_eq!(
        content(&context)["is_self"],
        false,
        "client metadata and registration do not prove self"
    );
    let inventory = client.call("session_list", json!({"instance_ref":"profile-a"}));
    let row = content(&inventory)["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session_ref"] == session)
        .expect("registered session is discoverable");
    assert_eq!(row["workspace"], workspace);

    let changed = json!({"node_ref":"worker-node","path":"/work/project-b","project_ref":"project-b","purpose":"implementation"});
    let update = json!({"session_ref":session,"workspace":changed,"request_key":"workspace-once"});
    content(&client.call("session_set_workspace", update.clone()));
    content(&client.call("session_set_workspace", update.clone()));
    let mut conflicting_workspace = update;
    conflicting_workspace["workspace"]["path"] = json!("/work/not-the-original-update");
    expect_error(&client.call("session_set_workspace", conflicting_workspace));
    // A replay of the initial registration must not undo the newer declaration.
    assert_eq!(
        content(&client.call("session_register", args.clone()))["session_ref"],
        session
    );
    drop(client);

    let mut restarted = Wire::open(&profile);
    let after_restart = restarted.call("session_context", json!({"session_ref":session}));
    assert_eq!(content(&after_restart)["workspace"], changed);
    let fresh_key = restarted.call("session_register", json!({"instance_ref":"profile-a","native_session_id":"existing-native","request_key":"register-again"}));
    assert_eq!(content(&fresh_key)["session_ref"], session);
    assert_eq!(fixture.binding_count(), 1);
    let after_reregister = restarted.call("session_context", json!({"session_ref":session}));
    assert_eq!(
        content(&after_reregister)["workspace"],
        changed,
        "omitted workspace must preserve the declaration"
    );

    let mut other = Wire::open(&other_profile);
    let other_registration = other.call("session_register", json!({"instance_ref":"profile-b","native_session_id":"existing-native","request_key":"register-once"}));
    let other_session = content(&other_registration)["session_ref"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(
        other_session, session,
        "native IDs are scoped to their browser profile"
    );
    assert_eq!(fixture.binding_count(), 2);
    expect_error(&other.call("session_context", json!({"session_ref":session})));
    expect_error(&other.call("deliver_message", json!({"session_ref":session,"message":"foreign-profile","mode":"queue","request_key":"foreign"})));
    assert!(fixture.native_calls("sendMessage").is_empty());
    drop(other);

    let delivery = json!({"session_ref":session,"message":"registered recipient","mode":"queue","request_key":"message-once"});
    let sent = restarted.call("deliver_message", delivery.clone());
    assert_eq!(sent["result"]["resultType"], "task", "{sent}");
    let task = sent["result"]["taskId"].as_str().unwrap().to_owned();
    let receipt = restarted.rpc("tasks/get", json!({"taskId":task}));
    assert_eq!(receipt["result"]["status"], "completed", "{receipt}");
    let replay = restarted.call("deliver_message", delivery);
    assert_eq!(replay["result"]["taskId"], task, "{replay}");
    let sends = fixture.native_calls("sendMessage");
    assert_eq!(sends.len(), 1, "a delivered request must not be sent twice");
    assert_eq!(sends[0]["profile"], "profile-a");
    assert_eq!(sends[0]["harness"], provider);
    assert_eq!(sends[0]["id"], "existing-native");
    let messages = restarted.call("session_messages", json!({"session_ref":session}));
    assert_eq!(
        content(&messages)["page"]["messages"][0]["text"],
        "registered recipient"
    );

    content(&restarted.call(
        "session_set_workspace",
        json!({"session_ref":session,"workspace":null,"request_key":"workspace-clear"}),
    ));
    let cleared = restarted.call("session_context", json!({"session_ref":session}));
    assert_eq!(content(&cleared)["workspace"], Value::Null);
    assert_eq!(content(&cleared)["session_ref"], session);
    assert_eq!(fixture.binding_count(), 2);

    content(&restarted.call(
        "session_stop",
        json!({"session_ref":session,"request_key":"stop-once"}),
    ));
    let held_registration = restarted.call("session_register", json!({"instance_ref":"profile-a","native_session_id":"existing-native","request_key":"register-after-stop"}));
    // Re-registration may retain the known address or reject a held session;
    // either result must preserve the hold and never enable another handoff.
    if held_registration["result"]["isError"] != true {
        assert_eq!(content(&held_registration)["session_ref"], session);
    }
    expect_error(&restarted.call("deliver_message", json!({"session_ref":session,"message":"blocked after stop","mode":"queue","request_key":"after-stop"})));
    assert_eq!(fixture.native_calls("sendMessage").len(), 1);
    drop(restarted);
}

#[test]
fn chatgpt_registration_survives_restart_and_routes_exactly_once() {
    registration("chatgpt");
}

#[test]
fn zai_registration_survives_restart_and_routes_exactly_once() {
    registration("zai");
}

#[test]
fn native_identity_mismatch_and_wrong_instance_never_register_or_send() {
    for provider in ["chatgpt", "zai"] {
        let fixture = Fixture::new();
        let profile = fixture.profile(provider, "profile-a");
        let mut client = Wire::open(&profile);
        for (index, native) in ["wrong-id", "wrong-harness", "missing"]
            .into_iter()
            .enumerate()
        {
            expect_error(&client.call("session_register", json!({"instance_ref":"profile-a","native_session_id":native,"request_key":format!("bad-{index}")})));
        }
        expect_error(&client.call("session_register", json!({"instance_ref":"foreign-profile","native_session_id":"existing-native","request_key":"wrong-instance"})));
        expect_error(&client.call("session_set_workspace", json!({"session_ref":"unregistered","workspace":{"node_ref":"worker","path":"/work/foreign"},"request_key":"foreign-workspace"})));
        assert_eq!(fixture.binding_count(), 0);
        assert!(fixture.native_calls("sendMessage").is_empty());
        assert!(fixture.native_calls("createSession").is_empty());
        drop(client);
    }
}
