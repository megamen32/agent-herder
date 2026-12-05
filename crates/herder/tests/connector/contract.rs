use super::{Fixture, codex_fixture_profile};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

struct Client {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    id: u32,
    transcript: Option<File>,
}

impl Client {
    fn open(f: &Fixture, transcript: Option<File>) -> Self {
        Self::open_with_peers(f, transcript, None)
    }
    fn open_with_peers(f: &Fixture, transcript: Option<File>, peers: Option<Value>) -> Self {
        Self::open_configured(f, transcript, peers, None)
    }
    fn open_configured(
        f: &Fixture,
        transcript: Option<File>,
        peers: Option<Value>,
        quota_proxy: Option<std::net::SocketAddr>,
    ) -> Self {
        let mut command = Command::new("timeout");
        command
            .args(["--kill-after=2", "45"])
            .arg(std::env::var_os("HERDER_COMPAT_BINARY").expect("build herder-compat first"))
            .arg("--trusted-owner-profile")
            .arg(&f.profile)
            .env_clear()
            .env("HOME", &f.root)
            .env("PATH", "/usr/bin:/bin")
            .env(
                "HERDER_NATIVE_COMMAND",
                env!("CARGO_BIN_EXE_herder_native_stdio"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(cache) = std::env::var_os("HERDER_WATCH_EXAMPLE_OCX_HOME") {
            command.env("OPENCODEX_HOME", cache);
        }
        if let Some(proxy) = quota_proxy {
            assert!(proxy.ip().is_loopback());
            command
                .env("HTTPS_PROXY", format!("http://{proxy}"))
                .env("MINIMAX_API_KEY", "synthetic-fixture");
        }
        if let Some(peers) = peers {
            command.env("HERDER_EXPORT_PEERS", peers.to_string());
        }
        let mut child = command.spawn().unwrap();
        let mut client = Self {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            transcript,
            id: 0,
        };
        let info = client.request(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{"roots":{},"elicitation":{}},
                "clientInfo":{"name":"connector-contract","version":"1"}
            }),
        );
        assert_eq!(info["protocolVersion"], "2025-06-18");
        assert!(info["capabilities"]["tools"].is_object());
        client.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        client
    }

    fn send(&mut self, msg: &Value) {
        if let Some(log) = &mut self.transcript {
            writeln!(log, "> {msg}").unwrap();
        }
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{msg}").unwrap();
        input.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(&json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}));
        let mut line = String::new();
        assert!(
            self.output.read_line(&mut line).unwrap() > 0,
            "{method}: unexpected EOF"
        );
        if let Some(log) = &mut self.transcript {
            write!(log, "< {line}").unwrap();
        }
        let msg: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(msg["id"], self.id, "{msg}");
        assert!(msg.get("error").is_none(), "{msg}");
        msg["result"].clone()
    }

    fn call(&mut self, name: &str, args: Value, error: bool) -> Value {
        let result = self.request("tools/call", json!({"name":name,"arguments":args}));
        assert_eq!(
            result["isError"].as_bool().unwrap_or(false),
            error,
            "{result}"
        );
        assert!(
            result["content"].is_array() && result["structuredContent"].is_object(),
            "{result}"
        );
        result["structuredContent"].clone()
    }

    fn create(&mut self, instance: &str, key: &str) -> String {
        let accepted = self.call(
            "create",
            json!({"action":"create","instance_ref":instance,
            "prompt":"unique test prompt","settings":{"reasoningEffort":"low"},"request_key":key}),
            false,
        );
        assert_eq!(accepted["native_task"], true);
        assert_eq!(accepted["status"], "working");
        let task_ref = accepted["task_ref"].as_str().unwrap();
        let task = self.call(
            "compat_task",
            json!({"action":"get","task_ref":task_ref}),
            false,
        );
        assert_eq!(task["taskId"], task_ref);
        assert_eq!(task["status"], "completed", "{task}");
        let done = &task["result"];
        assert_eq!(done["isError"], false, "{done}");
        assert_eq!(done["structuredContent"]["prompt"]["outcome"], "confirmed");
        done["structuredContent"]["create"]["session_ref"]
            .as_str()
            .unwrap()
            .into()
    }

    fn messages(&mut self, session: &str, error: bool) -> Value {
        self.call(
            "session",
            json!({"action":"messages","session_ref":session}),
            error,
        )
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // EOF lets the edge shut down its native child before timeout exits.
        drop(self.input.take());
        let _ = self.child.wait();
    }
}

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
        let quotas = c.call("discover", json!({"action":"model_quotas"}), false);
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
        let task=c.call("deliver",json!({"action":"session","session_ref":session,"mode":"start","request_key":"deliver-after-quota","message":"continue"}),false);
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
    Connection::open(a.root.join("state_5.sqlite")).unwrap().execute_batch(
        "CREATE TABLE threads(id TEXT PRIMARY KEY, archived INTEGER, cwd TEXT, updated_at INTEGER);
         INSERT INTO threads VALUES ('inventory-only',0,'/fixture',10);").unwrap();
    let log = std::env::var_os("HERDER_CONNECTOR_TRANSCRIPT").map(|p| File::create(p).unwrap());
    let mut client = Client::open(&a, log);
    let listing = client.request("tools/list", json!({}));
    let tools = listing["tools"].as_array().unwrap();
    let expected = [
        "discover",
        "sessions",
        "session",
        "create",
        "deliver",
        "resume",
        "stop",
        "search",
        "watch",
        "export",
        "automation",
        "resource",
        "configure",
        "permission",
        "human_request",
        "compat_task",
    ];
    let mut names = BTreeSet::new();
    for tool in tools {
        assert!(names.insert(tool["name"].as_str().unwrap()));
        assert_eq!(tool["inputSchema"]["type"], "object");
        jsonschema::validator_for(&tool["inputSchema"]).unwrap();
    }
    assert_eq!(names, expected.into_iter().collect());
    let nodes = client.call("discover", json!({"action":"nodes"}), false);
    assert_eq!(nodes["nodes"][0]["node_ref"], "local");
    let inventory = client.call(
        "sessions",
        json!({"action":"inventory","node_ref":"local","instance_ref":"codex-test"}),
        false,
    );
    assert_eq!(
        inventory["sessions"][0]["native_session_id"],
        "inventory-only"
    );
    assert!(inventory["sessions"][0].get("session_ref").is_none());
    let db = Connection::open(&a.db).unwrap();
    let counts = || {
        db.query_row("SELECT (SELECT count(*) FROM tasks),(SELECT count(*) FROM intents),(SELECT count(*) FROM session_bindings)", [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?))).unwrap()
    };
    let before = counts();
    let denied = client.call(
        "deliver",
        json!({"action":"session","mode":"queue","session_ref":"missing",
        "message":"never send","request_key":"missing"}),
        true,
    );
    assert_eq!(
        denied,
        json!({"code":"session_grant_required","effect":"none"})
    );
    assert_eq!(counts(), before);
    assert!(!a.root.join("sent").exists());
    let quotas = client.call("discover", json!({"action":"model_quotas"}), false);
    assert!(
        quotas["providers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|q| q["state"] == "unknown")
    );
    let own = client.create("codex-test", "a-create");
    let list = client.call("sessions", json!({"action":"list"}), false);
    assert_eq!(list["sessions"][0]["session_ref"], own);
    assert_eq!(
        client.messages(&own, false)["page"]["messages"][0]["text"],
        "unique test prompt"
    );
    let deliver = |client: &mut Client, key: &str, explicit: Option<&str>| {
        let mut args = json!({"action":"session","session_ref":own,"message":"edit","mode":"start","request_key":key});
        if let Some(effort) = explicit {
            args["settings"] = json!({"reasoningEffort":effort});
        }
        let handle = client.call("deliver", args, false);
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
        json!({"action":"set_session","session_ref":own,
        "settings":{"model":"fixture","reasoningEffort":effort,"serviceTier":"normal"}})
    };
    let updated = client.call("configure", settings("low"), false);
    assert_eq!(updated["message"], "applies from the next turn");
    assert_eq!(updated["observed"], settings("low")["settings"]);
    let rejected = client.call("configure", settings("extreme"), true);
    assert_eq!(rejected["code"], "unsupported_effort");
    assert_eq!(rejected["allowed"], json!(["low", "medium"]));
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
    let result = client.call("export", args.clone(), false);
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
    assert_eq!(client.call("export", args, false), result);
    assert_eq!(stamp, fs::metadata(path).unwrap().modified().unwrap());
    let refused = client.call(
        "export",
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
    let e = client.call("export", json!({"sessionId":"fake-thread"}), true);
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
    let v = client.call("export", json!({"sessionId":"remote-thread"}), false);
    assert_eq!(v["handle"]["host"], "peer");
    assert!(
        peer.root
            .join(".agent-herder/transcripts/codex/remote-thread.jsonl")
            .is_file()
    );
    assert!(!home.root.join(".agent-herder/transcripts").exists());
    let goal = json!({"action":"pin","sessionId":"remote-thread","goal":"Check peer result"});
    let pins = client.call("watch", goal, false);
    assert_eq!(pins["pins"][0]["target"]["hostId"], "peer");
    let status = client.call("watch", json!({"action":"status"}), false);
    assert_eq!(status["pins"][0]["state"], "idle", "{status}");
    assert_eq!(status["pins"][0]["lastResult"]["counts"]["messages"], 0);

    drop(client);
    let mut offline = Client::open_with_peers(&home, None, Some(json!({"peer":["/bin/false"]})));
    let e = offline.call(
        "export",
        json!({"sessionId":"remote-thread","hostId":"peer"}),
        true,
    );
    assert_eq!(e["code"], "owner_unreachable");
    assert_eq!(e["host"], "peer");
}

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
    let pin = json!({"action":"pin","sessionId":"watch-thread","goal":"Inspect result","note":"worker A"});
    let first = c.call("watch", pin.clone(), false);
    assert_eq!(c.call("watch", pin, false), first);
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
        "watch",
        json!({"action":"pin","target":offline,"goal":"check remote worker"}),
        false,
    );
    // Host/harness knowledge is not ownership evidence. Only the exact locally
    // authorized session or a trusted configured peer route may be pinned.
    c.call(
        "watch",
        json!({"action":"pin","target":{"hostId":"local","harness":"codex","nativeSessionId":"foreign-session"},"goal":"spoofed host match"}),
        true,
    );
    drop(c);
    let mut c = Client::open_with_peers(&a, None, Some(json!({"offline":["/bin/false"]})));
    let status = c.call("watch", json!({"action":"status"}), false);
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
    c.call(
        "watch",
        json!({"action":"mark_reported","targets":[target]}),
        false,
    );
    assert_eq!(
        c.call("watch", json!({"action":"status"}), false)["attention"],
        json!([])
    );
    assert_eq!(
        c.call("watch", json!({"action":"list","list":"elsewhere"}), false)["pins"],
        json!([])
    );
    drop(c);
    let mut b = Fixture::new();
    b.profile = a.root.join("watch-other.json");
    let mut profile = codex_fixture_profile(&b, "other-thread");
    profile["database"] = json!(a.db);
    profile["gate"] = json!(a.gate);
    profile["owner"]["principal"] = json!("owner-b");
    fs::write(&b.profile, profile.to_string()).unwrap();
    let mut other = Client::open(&b, None);
    assert_eq!(
        other.call("watch", json!({"action":"list"}), false)["pins"],
        json!([])
    );
    other.call(
        "watch",
        json!({"action":"pin","target":target,"goal":"foreign"}),
        true,
    );
    other.call("watch", json!({"action":"unpin","target":target}), false);
    other.call("watch", json!({"action":"mark_reported"}), false);
    drop(other);
    let mut c = Client::open(&a, None);
    let pins = c.call("watch", json!({"action":"list"}), false);
    assert_eq!(pins["pins"].as_array().unwrap().len(), 2);
    assert!(pins["pins"][1]["lastReportedAt"].is_null());
    c.call("watch", json!({"action":"unpin","target":target}), false);
    assert_eq!(
        c.call("watch", json!({"action":"unpin","target":offline}), false)["pins"],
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
    let status = parent_a.call("watch", json!({"action":"status"}), false);
    let ids: BTreeSet<_> = status["pins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["target"]["nativeSessionId"].as_str().unwrap())
        .collect();
    assert_eq!(ids, BTreeSet::from(["child-one", "child-two"]), "{status}");
    parent_a.call("watch", json!({"action":"mark_reported"}), false);
    let listed = parent_a.call("sessions", json!({"action":"list","scope":"mine"}), false);
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 2, "{listed}");
    drop(parent_a);

    configure("child-two", Some("parent-b"));
    let mut parent_b = Client::open(&fixture, None);
    assert_eq!(
        parent_b.call("watch", json!({"action":"status"}), false)["pins"],
        json!([])
    );
    assert_eq!(
        parent_b.call("sessions", json!({"action":"list"}), false)["sessions"],
        json!([])
    );
    let all = parent_b.call("sessions", json!({"action":"list","scope":"all"}), false);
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
    let profile = json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{"principal":"watch-example","node":host,"instance":"local-snapshot","executable":exe,"code_home":f.root,"cwd":f.root}});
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
        c.call("session",json!({"action":"register","instance_ref":"local-snapshot","native_session_id":id,"request_key":format!("example-{i}")}),false);
        c.call("watch",json!({"action":"pin","sessionId":id,"goal":"Review local session","note":"Read-only rollout snapshot"}),false);
    }
    let status = c.call("watch", json!({"action":"status"}), false);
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
        let session = c.call(
            "session",
            json!({"action":"status","session_ref":ids[0]}),
            false,
        );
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
        let quotas = c.call("discover", json!({"action":"model_quotas"}), false);
        assert_eq!(quotas["providers"].as_array().unwrap().len(), 3);
        assert_eq!(status["quotas"]["codex"]["state"], "unknown");
    }
    fs::write(
        std::env::var("HERDER_WATCH_EXAMPLE_OUTPUT").unwrap(),
        serde_json::to_vec_pretty(&status).unwrap(),
    )
    .unwrap();
}
