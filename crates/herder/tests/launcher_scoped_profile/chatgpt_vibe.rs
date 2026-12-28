use super::*;

#[test]
fn one_core_routes_two_chatgpt_accounts_and_restores_tasks_after_restart() {
    use std::io::{BufRead, BufReader, Write};
    let a = Fixture::new();
    let b = Fixture::new();
    for (i, f) in [&a, &b].into_iter().enumerate() {
        f.migrate_v4();
        let script = f.root.join("adapter.py");
        fs::write(&script, r#"import json,os,sys
home=os.environ['HOME']; log=os.path.join(home,'messages.json')
def messages():
 return json.load(open(log)) if os.path.exists(log) else []
for line in sys.stdin:
 r=json.loads(line);m=r['method'];p=r.get('params',{})
 if m=='initialize':v={'harness':'chatgpt','capabilities':{'methods':['init','createSession','sendMessage','getSession','getSessionMessages','listSessions','archiveSession'],'deliveryModes':['queue']}}
 elif m=='init':
  open(os.path.join(home,'parent-pid'),'w').write(str(os.getppid()));v=None
 elif m=='createSession':v={'id':'same-native-id','harness':'chatgpt'}
 elif m=='getSession':v={'id':p['id'],'harness':'chatgpt','status':'idle','cwd':home}
 elif m=='listSessions':v=[{'id':'same-native-id','harness':'chatgpt','status':'idle','cwd':home}]
 elif m=='getSessionMessages':v=messages()
 elif m=='sendMessage':
  rows=messages();mid='msg-'+str(len(rows));rows.append({'id':mid,'role':'user','text':p['options']['message']})
  json.dump(rows,open(log,'w'));v={'ok':True,'admitted':True,'nativeInputMessageId':mid,'inputId':p['options']['inputId']}
 elif m=='archiveSession':
  open(os.path.join(home,'archived'),'a').write('1');v={'ok':True,'sessionId':p['id']}
 else:raise Exception(m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            &f.profile,
            serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
            "kind":"chatgpt","principal":"owner","node":"node","instance":format!("chatgpt-{i}"),
            "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":script,
            "code_home":f.root,"cwd":f.root}})
            .to_string(),
        )
        .unwrap();
    }
    let binary = std::env::var_os("HERDER_V1_CANDIDATE_BINARY")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_herder_native_stdio").into());
    let meta = serde_json::json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},"io.modelcontextprotocol/clientInfo":{"name":"two-profiles","version":"1"}});
    let mut sessions = Vec::new();
    let mut tasks = Vec::new();
    for restart in [false, true] {
        for f in [&a, &b] {
            let _ = fs::remove_file(f.root.join("parent-pid"));
        }
        let mut child = Command::new(&binary)
            .env_remove("CODEX_THREAD_ID")
            .arg("--trusted-owner-profile")
            .arg(&a.profile)
            .arg("--trusted-owner-profile")
            .arg(&b.profile)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut seq = 0;
        let mut call = |method: &str, mut params: serde_json::Value| {
            params["_meta"] = meta.clone();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            loop {
                seq += 1;
                writeln!(
                    input,
                    "{}",
                    serde_json::json!({"jsonrpc":"2.0","id":seq,"method":method,"params":params})
                )
                .unwrap();
                input.flush().unwrap();
                let mut line = String::new();
                output.read_line(&mut line).unwrap();
                assert!(!line.is_empty(), "core exited before reply");
                let response = serde_json::from_str::<serde_json::Value>(&line).unwrap();
                // Repeat only an explicitly effect-free operation, preserving
                // the registration key and all arguments across contention.
                if method != "tools/call"
                    || !fixture_retryable_scope_busy(
                        params["name"].as_str().unwrap_or_default(),
                        &params["arguments"],
                        &response["result"]["structuredContent"],
                    )
                    || std::time::Instant::now() >= deadline
                {
                    return response;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        };
        let discover = call(
            "tools/call",
            serde_json::json!({"name":"discover_instances","arguments":{}}),
        );
        assert_eq!(
            discover["result"]["structuredContent"]["instances"]
                .as_array()
                .unwrap()
                .len(),
            2,
            "{discover}"
        );
        let implicit = call(
            "tools/call",
            serde_json::json!({"name":"session_context","arguments":{}}),
        );
        assert_eq!(
            implicit["result"]["structuredContent"]["code"], "self_binding_required",
            "{implicit}"
        );
        for f in [&a, &b] {
            assert!(!f.root.join("parent-pid").exists());
        }
        for i in 0..2 {
            if !restart {
                let create = call(
                    "tools/call",
                    serde_json::json!({"name":"session_create","arguments":{"instance_ref":format!("chatgpt-{i}"),"prompt":format!("account-{i}"),"request_key":"same-key"}}),
                );
                let task = create["result"]["taskId"]
                    .as_str()
                    .unwrap_or_else(|| panic!("missing create task: {create}"))
                    .to_owned();
                let receipt_deadline =
                    std::time::Instant::now() + std::time::Duration::from_secs(8);
                let receipt = loop {
                    let receipt = call("tasks/get", serde_json::json!({"taskId":task}));
                    match receipt["result"]["status"].as_str() {
                        Some("completed") => break receipt,
                        Some("working") if std::time::Instant::now() < receipt_deadline => {
                            std::thread::sleep(std::time::Duration::from_millis(20));
                        }
                        _ => panic!("{receipt}"),
                    }
                };
                assert_eq!(receipt["result"]["status"], "completed", "{receipt}");
                sessions.push(
                    receipt["result"]["result"]["structuredContent"]["create"]["session_ref"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                );
                tasks.push(task);
                let deliver = call(
                    "tools/call",
                    serde_json::json!({"name":"deliver_message","arguments":{"session_ref":sessions[i],"message":format!("follow-{i}"),"mode":"queue","request_key":"same-deliver-key"}}),
                );
                assert!(deliver["result"]["taskId"].is_string(), "{deliver}");
            } else {
                let receipt_deadline =
                    std::time::Instant::now() + std::time::Duration::from_secs(8);
                let receipt = loop {
                    let receipt = call("tasks/get", serde_json::json!({"taskId":tasks[i]}));
                    match receipt["result"]["status"].as_str() {
                        Some("completed") => break receipt,
                        Some("working") if std::time::Instant::now() < receipt_deadline => {
                            std::thread::sleep(std::time::Duration::from_millis(20));
                        }
                        _ => panic!("{receipt}"),
                    }
                };
                assert_eq!(receipt["result"]["status"], "completed", "{receipt}");
            }
            let read = call(
                "tools/call",
                serde_json::json!({"name":"session_messages","arguments":{"session_ref":sessions[i]}}),
            );
            assert_eq!(
                fs::read_to_string([&a, &b][i].root.join("parent-pid")).unwrap(),
                child.id().to_string()
            );
            let rows = read["result"]["structuredContent"]["page"]["messages"]
                .as_array()
                .expect("messages");
            assert_eq!(rows.len(), 2, "{read}");
            assert_eq!(rows[0]["text"], format!("account-{i}"));
            assert_eq!(rows[1]["text"], format!("follow-{i}"));
            let context = call(
                "tools/call",
                serde_json::json!({"name":"session_context","arguments":{"session_ref":sessions[i]}}),
            );
            assert_eq!(
                context["result"]["structuredContent"]["session_ref"], sessions[i],
                "{context}"
            );
            assert_eq!(
                context["result"]["structuredContent"]["address"]["instance"]["instance_id"],
                format!("chatgpt-{i}"),
                "{context}"
            );
            assert_eq!(
                context["result"]["structuredContent"]["is_self"], false,
                "{context}"
            );
        }
        // A session known only to B resolves through the shared registry, including
        // when the first server consulted belongs to A and after an owner restart.
        let register = call(
            "tools/call",
            serde_json::json!({"name":"session_register","arguments":{
                "instance_ref":"chatgpt-1","native_session_id":"only-in-b","request_key":"register-b"
            }}),
        );
        let registered = &register["result"]["structuredContent"]["session_ref"];
        assert!(registered.is_string(), "{register}");
        let resolve = call(
            "tools/call",
            serde_json::json!({"name":"session_resolve","arguments":{
                "harness":"chatgpt","node_ref":"node","native_session_id":"only-in-b"
            }}),
        );
        assert_eq!(
            &resolve["result"]["structuredContent"]["session_ref"], registered,
            "{resolve}"
        );
        assert_eq!(
            resolve["result"]["structuredContent"]["owner"]["instance_ref"],
            "chatgpt-1"
        );
        let ambiguous = call(
            "tools/call",
            serde_json::json!({"name":"session_resolve","arguments":{
                "harness":"chatgpt","node_ref":"node","native_session_id":"same-native-id"
            }}),
        );
        assert_eq!(
            ambiguous["result"]["structuredContent"]["code"], "ambiguous_native_session",
            "{ambiguous}"
        );
        let archive = call(
            "tools/call",
            serde_json::json!({"name":"session_archive","arguments":{"session_ref":sessions[0],"request_key":"archive-first"}}),
        );
        assert_eq!(
            archive["result"]["structuredContent"]["archived"], true,
            "{archive}"
        );
        assert_eq!(fs::read_to_string(a.root.join("archived")).unwrap(), "1");
        assert!(!b.root.join("archived").exists());
        let foreign = call(
            "tools/call",
            serde_json::json!({"name":"session_create","arguments":{"instance_ref":"foreign","prompt":"never","request_key":"forbidden"}}),
        );
        assert_eq!(foreign["result"]["isError"], true);
        child.kill().unwrap();
        let _ = child.wait();
    }
}

fn vibe_owner_profile(f: &Fixture, kind: &str, env: serde_json::Value) -> serde_json::Value {
    let script = f.root.join("vibe-runner.js");
    fs::write(
        &script,
        "// profile validation must never launch this runner",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o600)).unwrap();
    serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
        "kind":kind,"principal":"owner","node":"node","instance":format!("{kind}-vibe"),
        "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":script,
        "ahap_env":env,"code_home":f.root,"cwd":f.root}})
}

fn safe_vibe_env() -> serde_json::Value {
    serde_json::json!({
        "AHAP_BROWSER_TRANSPORT":"vibe",
        "AHAP_BROWSER_ACCOUNT_SCOPE":"a".repeat(64),
        "AHAP_BROWSER_VIBE_TARGET":"mac-mini",
        "AHAP_BROWSER_VIBE_SESSION_ID":"session_1",
        "AGENT_HERDER_VIBE_MAC_SSH_TARGET":"fixture-user@fixture-host",
        "AGENT_HERDER_VIBE_MAC_NODE_PATH":"/tmp/fixture-node",
        "AGENT_HERDER_VIBE_MAC_CLI_PATH":"/tmp/fixture-vibe-cli"
    })
}

#[test]
fn fresh_authorities_do_not_require_a_legacy_migration_snapshot() {
    use herder::application::scoped_stop::migration_quarantine::digest;
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader, Write};

    let legacy = Fixture::new();
    let added = Fixture::new();
    let remote_codex = Fixture::new();
    let binary = std::env::var_os("HERDER_V1_CANDIDATE_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_herder_native_stdio")));
    let browser_executable = legacy.root.join("herder-browser");
    fs::copy(env!("CARGO_BIN_EXE_herder-browser"), &browser_executable).unwrap();
    let source = legacy.root.join("sealed-legacy-records.json");
    let source_hash = "a".repeat(64);
    let inventory = digest(format!("{}\0{}\n", source.display(), source_hash).as_bytes());
    let snapshot = json!({
        "version":1, "kind":"herder-legacy-quarantine", "epoch":"migration-fixture",
        "authority_generation":"generation", "node_ref":"node", "instance_ref":"zai-existing",
        "writer_drain_sha256":"b".repeat(64), "inventory_sha256":inventory,
        "sources":[{"path":source,"sha256":source_hash}],
        "records":[{
            "record_ref":"legacy-job", "source_path":source, "source_sha256":source_hash,
            "record_sha256":"c".repeat(64), "request_keys":["old-delivery"], "outcome":"unknown",
            "holds":[{"node_ref":"node","instance_ref":"zai-existing","native_session_id":"old-chat"}]
        }]
    });
    legacy.migrate_v4();
    added.migrate_v4();
    Writer::open_file(&legacy.db)
        .unwrap()
        .put_setting_once(
            "migration:legacy",
            "quarantine:v1",
            &snapshot.to_string(),
            "fixture",
        )
        .unwrap();
    for (fixture, instance) in [(&legacy, "zai-existing"), (&added, "zai-added")] {
        let profile = json!({"database":fixture.db,"gate":fixture.gate,"generation":"generation","owner":{
            "kind":"zai","node":"node","instance":instance,"principal":"owner",
            "executable":browser_executable,"cwd":fixture.root,"code_home":fixture.root,
            "ahap_env":{"AHAP_BROWSER_TRANSPORT":"direct-cdp",
                "AHAP_BROWSER_CDP_WS_URL":"ws://127.0.0.1:9222/devtools/browser/migration-fixture",
                "AHAP_BROWSER_CDP_CONTEXT_ID":"fixture-context",
                "AHAP_BROWSER_CDP_TARGET_ID":instance,
                "AHAP_BROWSER_ACCOUNT_SCOPE":"a".repeat(64)}
        }});
        fs::write(&fixture.profile, profile.to_string()).unwrap();
    }
    remote_codex.migrate_v4();
    let wrapper = remote_codex.root.join("remote-codex.py");
    fs::write(&wrapper, "# Profile fixture, never invoked by wait_status").unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let profile = json!({
        "database": remote_codex.db, "gate": remote_codex.gate, "generation": "generation",
        "owner": {
            "kind": "codex", "node": "node", "instance": "codex-added", "principal": "owner",
            "fresh_remote_codex_authority": true,
            "executable": fs::canonicalize("/usr/bin/python3").unwrap(), "ahap_script": wrapper,
            "cwd": remote_codex.root, "code_home": remote_codex.root
        }
    });
    fs::write(&remote_codex.profile, profile.to_string()).unwrap();

    let mut child = Command::new(&binary)
        .arg("--trusted-owner-profile")
        .arg(&legacy.profile)
        .arg("--trusted-owner-profile")
        .arg(&added.profile)
        .arg("--trusted-owner-profile")
        .arg(&remote_codex.profile)
        .env("AGENT_HERDER_MIGRATION_EPOCH", "migration-fixture")
        .env(
            "AGENT_HERDER_MIGRATION_NEW_AUTHORITIES",
            r#"[["node","zai-added","generation"],["node","codex-added","generation"]]"#,
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut wait = |id, native| {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{},
                "io.modelcontextprotocol/clientInfo":{"name":"browser-migration-fixture","version":"1"}},
            "name":"automation_wait_status","arguments":{"harness":"zai","node_ref":"node","native_session_id":native}
        }})).unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert!(reply["result"]["structuredContent"].is_object(), "{reply}");
        reply["result"]["structuredContent"].clone()
    };
    let current = wait(1, "herder-migration-readiness:migration-fixture");
    let hold = wait(2, "old-chat");
    drop(input);
    child.wait().unwrap();
    assert_eq!(current["complete"], true, "{current}");
    let proofs = current["migration_authorities"].as_array().unwrap();
    assert_eq!(proofs.len(), 1);
    assert_eq!(proofs[0]["instance_ref"], "zai-existing");
    assert_eq!(proofs[0]["required_epoch"], "migration-fixture");
    assert_eq!(hold["reason"], "legacy_target_quarantined", "{hold}");
}

#[test]
fn trusted_vibe_profile_accepts_exact_browser_binding_and_isolated_relay() {
    let f = Fixture::new();
    for kind in ["chatgpt", "zai"] {
        for isolated in [false, true] {
            let mut env = safe_vibe_env();
            if isolated {
                env["AHAP_BROWSER_VIBE_TARGET"] = "server-100".into();
                env.as_object_mut()
                    .unwrap()
                    .remove("AGENT_HERDER_VIBE_MAC_SSH_TARGET");
                env.as_object_mut()
                    .unwrap()
                    .remove("AGENT_HERDER_VIBE_MAC_NODE_PATH");
                env.as_object_mut()
                    .unwrap()
                    .remove("AGENT_HERDER_VIBE_MAC_CLI_PATH");
                env["AGENT_HERDER_VIBE_SERVER_CLI_PATH"] = "/tmp/fixture-server-vibe-cli".into();
                env["AHAP_BROWSER_VIBE_RELAY_PORT"] = "19898".into();
                env["AHAP_BROWSER_VIBE_STATE_DIR"] =
                    "/tmp/agent-herder-fixture/herder-ci-vibe".into();
            }
            fs::write(
                &f.profile,
                vibe_owner_profile(&f, kind, env.clone()).to_string(),
            )
            .unwrap();
            let opened = scoped_profile::open_owner(&f.profile).unwrap();
            assert_eq!(opened.owner.kind, kind);
            assert_eq!(
                opened
                    .owner
                    .ahap_env
                    .get("AHAP_BROWSER_VIBE_SESSION_ID")
                    .unwrap(),
                "session_1"
            );
            assert_eq!(opened.owner.ahap_env.len(), env.as_object().unwrap().len());
        }
    }
}

#[test]
fn trusted_vibe_profile_rejects_missing_binding_before_runner_launch() {
    let f = Fixture::new();
    for missing in [
        "AHAP_BROWSER_VIBE_TARGET",
        "AHAP_BROWSER_VIBE_SESSION_ID",
        "AHAP_BROWSER_ACCOUNT_SCOPE",
    ] {
        let mut env = safe_vibe_env();
        env.as_object_mut().unwrap().remove(missing);
        fs::write(
            &f.profile,
            vibe_owner_profile(&f, "chatgpt", env).to_string(),
        )
        .unwrap();
        assert!(
            scoped_profile::open_owner(&f.profile).is_err(),
            "missing {missing}"
        );
    }
    let mut env = safe_vibe_env();
    env["AHAP_BROWSER_VIBE_RELAY_PORT"] = "19898".into();
    fs::write(&f.profile, vibe_owner_profile(&f, "zai", env).to_string()).unwrap();
    assert!(
        scoped_profile::open_owner(&f.profile).is_err(),
        "a custom relay needs isolated state"
    );
}

#[test]
fn trusted_vibe_profile_rejects_unsafe_binding_and_ambiguous_transport() {
    let f = Fixture::new();
    for (name, value) in [
        ("AHAP_BROWSER_VIBE_TARGET", "foreign"),
        ("AHAP_BROWSER_VIBE_SESSION_ID", "session_1;touch injected"),
        ("AHAP_BROWSER_VIBE_SESSION_ID", ""),
        ("AHAP_BROWSER_VIBE_RELAY_PORT", "1023"),
        ("AHAP_BROWSER_VIBE_RELAY_PORT", "65535"),
        ("AHAP_BROWSER_VIBE_RELAY_PORT", "19888;true"),
        ("AHAP_BROWSER_VIBE_STATE_DIR", "relative/state"),
        (
            "AHAP_BROWSER_VIBE_STATE_DIR",
            "/tmp/agent-herder-fixture/../other",
        ),
        (
            "AHAP_BROWSER_VIBE_STATE_DIR",
            "/tmp/agent-herder-fixture/state;true",
        ),
        ("AHAP_BROWSER_ACCOUNT_SCOPE", "not-an-account-hash"),
        ("AHAP_BROWSER_TRANSPORT", "mac-mini"),
    ] {
        let mut env = safe_vibe_env();
        env[name] = value.into();
        fs::write(
            &f.profile,
            vibe_owner_profile(&f, "chatgpt", env).to_string(),
        )
        .unwrap();
        assert!(
            scoped_profile::open_owner(&f.profile).is_err(),
            "invalid {name}"
        );
    }
}

#[test]
fn trusted_vibe_profile_keeps_unknown_and_process_environment_rejected() {
    let f = Fixture::new();
    for name in [
        "AHAP_BROWSER_VIBE_COMMAND",
        "AHAP_BROWSER_VIBE_ARGS",
        "AHAP_BROWSER_VIBE_TOKEN",
        "NODE_OPTIONS",
        "HOME",
        "AHAP_HARNESS",
    ] {
        let mut env = safe_vibe_env();
        env[name] = "invalid".into();
        fs::write(&f.profile, vibe_owner_profile(&f, "zai", env).to_string()).unwrap();
        assert!(
            scoped_profile::open_owner(&f.profile).is_err(),
            "must reject {name}"
        );
    }
    fs::write(
        &f.profile,
        vibe_owner_profile(&f, "codex", safe_vibe_env()).to_string(),
    )
    .unwrap();
    assert!(
        scoped_profile::open_owner(&f.profile).is_err(),
        "Vibe keys cannot cross into Codex"
    );
}
