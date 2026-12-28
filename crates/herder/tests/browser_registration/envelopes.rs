use super::*;

#[test]
fn ordinary_browser_and_scriptless_opencode_envelopes_reach_registered_sessions() {
    let fixture = Fixture::new();
    let python = fs::canonicalize("/usr/bin/python3").unwrap();
    let mut http = HttpFixture(
        Command::new(&python)
            .args(["-I", "-B", "-c", OPENCODE_HTTP])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let port: u16 = BufReader::new(http.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap()
        .parse()
        .unwrap();
    let endpoint = format!("http://127.0.0.1:{port}");
    let profile = |name: &str, script: Option<&Path>| {
        let path = fixture.root.join(name);
        let mut owner = json!({"kind":"opencode","principal":"owner","node":"opencode-node","instance":"oc",
            "executable":python,"code_home":fixture.root,"cwd":fixture.root,"ahap_base_url":endpoint});
        if let Some(script) = script {
            owner["ahap_script"] = json!(script);
        }
        write_private(
            &path,
            json!({"owner":owner,"database":fixture.db,"gate":fixture.gate,
            "generation":"registration-test"})
            .to_string(),
        );
        path
    };
    let oc =
        json!({"hostId":"opencode-node","harness":"opencode","nativeSessionId":"ses_mesh_fixture"});
    // Register the pre-existing OpenCode session with the same owner before opening its scriptless binding.
    let register = |wire: &mut Wire, instance: &str, address: &Value| {
        let reply = wire.call(
            "session_register",
            json!({"instance_ref":instance,
            "native_session_id":address["nativeSessionId"],"request_key":"register"}),
        );
        content(&reply)["session_ref"].as_str().unwrap().to_owned()
    };
    let oc_ref = register(
        &mut Wire::open(&profile("register.json", Some(&fixture.script))),
        "oc",
        &oc,
    );
    let native_profile = profile("native.json", None);
    let other_native_profile = fixture.profile("zai", "secondary-browser");
    {
        let mut client = Wire::ordinary_many(&[&native_profile, &other_native_profile]);
        let listing = client.call("discover_instances", json!({}));
        let rows = content(&listing)["instances"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .any(|row| row["harness"] == "opencode" && row["instance_ref"] == "oc")
        );
        assert!(
            rows.iter()
                .any(|row| row["harness"] == "zai" && row["instance_ref"] == "secondary-browser")
        );
        let nodes = client.call("discover_nodes", json!({}));
        assert_eq!(content(&nodes)["nodes"].as_array().unwrap().len(), 2);
        let scoped = client.call("discover_instances", json!({"node_ref":"opencode-node"}));
        assert_eq!(content(&scoped)["instances"].as_array().unwrap().len(), 1);
        assert_eq!(content(&scoped)["instances"][0]["instance_ref"], "oc");
    }
    for kind in ["chatgpt", "zai"] {
        let browser_fixture = Fixture::new();
        let address =
            json!({"hostId":"browser-node","harness":kind,"nativeSessionId":"existing-native"});
        let browser_profile = browser_fixture.profile(kind, kind);
        let other_browser_profile = browser_fixture.profile(kind, "secondary-browser");
        let browser_ref = register(&mut Wire::ordinary(&browser_profile), kind, &address);
        for (path, other, session_ref, target, sender) in [
            (
                &native_profile,
                &other_native_profile,
                &oc_ref,
                &oc,
                &address,
            ),
            (
                &browser_profile,
                &other_browser_profile,
                &browser_ref,
                &address,
                &oc,
            ),
        ] {
            let marker = format!("{kind}-to-{}", target["harness"].as_str().unwrap());
            let envelope =
                json!({"target":target,"sender":sender,"inputId":marker,"message":marker});
            let first = Wire::ordinary(path).call("deliver_envelope", envelope.clone());
            assert_eq!(content(&first)["outcome"], "confirmed");

            // A separate owner connection reads durable evidence and independent native history.
            let mut reader = Wire::ordinary_many(&[other, path]);
            let native_id = &content(&first)["native_receipt_id"];
            assert_eq!(
                &content(&reader.call("deliver_envelope", envelope.clone()))["native_receipt_id"],
                native_id
            );
            let mut changed = envelope.clone();
            changed["sender"]["nativeSessionId"] = json!("other-source");
            assert_eq!(
                &content(&reader.call("deliver_envelope", changed.clone()))["native_receipt_id"],
                native_id
            );
            changed["message"] = json!("different payload");
            let conflict = reader.call("deliver_envelope", changed);
            assert_eq!(
                conflict["result"]["structuredContent"]["code"], "idempotency_conflict",
                "{conflict}"
            );
            let mut unknown = envelope;
            unknown["target"]["nativeSessionId"] = json!("unregistered");
            expect_error(&reader.call("deliver_envelope", unknown));
            let resolved = reader.call(
                "session_resolve",
                json!({"node_ref":target["hostId"],
                "harness":target["harness"],"native_session_id":target["nativeSessionId"]}),
            );
            assert_eq!(content(&resolved)["session_ref"], *session_ref);
            let receipt = reader.call(
                "deliver_receipt",
                json!({"session_ref":session_ref,"request_key":marker}),
            );
            let proof = &content(&receipt)["native_receipt"];
            assert_eq!(&proof["native_id"], native_id);
            assert_eq!(&proof["sender"], sender);
            assert_eq!(
                proof["target"]["native_session_id"],
                target["nativeSessionId"]
            );
            let history = reader.call("session_messages", json!({"session_ref":session_ref}));
            let messages = content(&history)["page"]["messages"].as_array().unwrap();
            let received: Vec<_> = messages
                .iter()
                .filter(|row| row["text"] == marker)
                .collect();
            assert_eq!(received.len(), 1);
            if target["harness"] == "opencode" {
                assert_eq!(received[0]["id"], proof["native_id"]);
            } else {
                let reference = native_id
                    .as_str()
                    .unwrap()
                    .strip_prefix("ahap-receipt:v1:")
                    .unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(reference).unwrap(),
                    json!({"kind":"message","native_id":received[0]["id"]})
                );
            }
        }
        register(
            &mut Wire::ordinary(&other_browser_profile),
            "secondary-browser",
            &address,
        );
        let mut multi = Wire::ordinary_many(&[&other_browser_profile, &browser_profile]);
        let ambiguous = multi.call(
            "deliver_envelope",
            json!({"sender":oc,"target":address,
            "inputId":"ambiguous","message":"must not be submitted"}),
        );
        expect_error(&ambiguous);
        assert_eq!(browser_fixture.native_calls("sendMessage").len(), 1);
    }
}
