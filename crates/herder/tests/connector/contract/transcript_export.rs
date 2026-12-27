#[test]
#[ignore = "requires separately built HERDER_COMPAT_BINARY"]
fn transcript_digest_over_stdio() {
    use sha2::{Digest, Sha256};
    let fixture = Fixture::new();
    let profile = codex_fixture_profile(&fixture, "fake-thread");
    fs::write(&fixture.profile, profile.to_string()).unwrap();
    let mut client = Client::open(&fixture, None);
    client.create("codex-test", "export-create");
    let directory = fixture.root.join("sessions");
    fs::create_dir_all(&directory).unwrap();
    let records = [
        json!({"type":"session_meta","payload":{"id":"fake-thread"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"проверка экспорта"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"x".repeat(20000)}]}}),
    ];
    let bytes = records.map(|r| r.to_string() + "\n").concat();
    fs::write(directory.join("fixture.jsonl"), &bytes).unwrap();
    let args = json!({"sessionId":"fake-thread","maxTokens":512,"query":"ПРОВЕРКА"});
    let result = client.call("session_export", args.clone(), false);
    let handle = &result["handle"];
    let path = std::path::Path::new(handle["path"].as_str().unwrap());
    assert_eq!(
        path,
        fixture
            .root
            .join(".agent-herder/transcripts/codex/fake-thread.jsonl")
    );
    assert_eq!(fs::read(path).unwrap(), bytes.as_bytes());
    assert_eq!(
        handle["sha256"],
        Sha256::digest(bytes.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    assert_eq!(handle["lineCount"], 3);
    assert!(result["digest"].to_string().len() <= 512);
    assert!(result.get("bytes_base64").is_none());
    assert!(!result.to_string().contains(&"x".repeat(512)));
    let stamp = fs::metadata(path).unwrap().modified().unwrap();
    assert_eq!(client.call("session_export", args, false), result);
    assert_eq!(stamp, fs::metadata(path).unwrap().modified().unwrap());
    let refused = client.call(
        "session_export",
        json!({"sessionId":"fake-thread","inline":true}),
        true,
    );
    assert_eq!(refused["code"], "inline_limit_exceeded");
    assert_eq!(refused["handle"], *handle);
    let manifest: Value =
        serde_json::from_slice(&fs::read(handle["manifestPath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(manifest["target"]["source"], result["source"]);
    assert_eq!(manifest["target"]["complete"], true);
    assert_eq!(manifest["lineage"]["session_ref"], result["session_ref"]);
    assert_eq!(result["digest"]["status"], "idle");
    assert_eq!(result["digest"]["counts"]["messages"], 2);
    assert!(
        handle["ref"]["arguments"]["code"]
            .as_str()
            .unwrap()
            .contains("max_bytes:8192")
    );
    let archived = fixture.root.join(".agent-herder/transcripts");
    fs::rename(&archived, fixture.root.join("saved-transcripts")).unwrap();
    let outside = Fixture::new();
    std::os::unix::fs::symlink(&outside.root, &archived).unwrap();
    let e = client.call("session_export", json!({"sessionId":"fake-thread"}), true);
    assert_eq!(e["code"], "archive_write_failed");
    assert!(!outside.root.join("codex").exists());
}

#[test]
#[ignore = "requires separately built HERDER_COMPAT_BINARY"]
fn export_resolves_peer_before_writing() {
    let home = Fixture::new();
    let peer = Fixture::new();
    let local = codex_fixture_profile(&home, "local-thread");
    fs::write(&home.profile, local.to_string()).unwrap();
    let mut remote = codex_fixture_profile(&peer, "remote-thread");
    remote["owner"]["node"] = json!("peer");
    fs::write(&peer.profile, remote.to_string()).unwrap();
    {
        let mut client = Client::open(&peer, None);
        client.create("codex-test", "remote-create");
    }
    fs::create_dir_all(peer.root.join("sessions")).unwrap();
    fs::write(
        peer.root.join("sessions/fixture.jsonl"),
        r#"{"type":"session_meta","payload":{"id":"remote-thread"}}"#,
    )
    .unwrap();
    let peers = json!({"peer":[env!("CARGO_BIN_EXE_herder_native_stdio"),"--trusted-owner-profile",peer.profile]});
    let mut client = Client::open_with_peers(&home, None, Some(peers));
    let v = client.call(
        "session_export",
        json!({"sessionId":"remote-thread"}),
        false,
    );
    assert_eq!(v["handle"]["host"], "peer");
    assert!(
        peer.root
            .join(".agent-herder/transcripts/codex/remote-thread.jsonl")
            .is_file()
    );
    assert!(!home.root.join(".agent-herder/transcripts").exists());
    let goal = json!({"sessionId":"remote-thread","goal":"Check peer result"});
    let pins = client.call("watch_pin", goal, false);
    assert_eq!(pins["pins"][0]["target"]["hostId"], "peer");
    let status = client.call("watch_status", json!({}), false);
    assert_eq!(status["pins"][0]["state"], "idle", "{status}");
    assert_eq!(status["pins"][0]["lastResult"]["counts"]["messages"], 0);

    drop(client);
    let mut offline = Client::open_with_peers(&home, None, Some(json!({"peer":["/bin/false"]})));
    let e = offline.call(
        "session_export",
        json!({"sessionId":"remote-thread","hostId":"peer"}),
        true,
    );
    assert_eq!(e["code"], "owner_unreachable");
    assert_eq!(e["host"], "peer");
}
