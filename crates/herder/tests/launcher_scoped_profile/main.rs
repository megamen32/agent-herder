#![cfg(target_os = "linux")]
#![allow(dead_code)]
mod owner_enroll {
    pub use herder::adapters::profiles;
} // scoped_profile.rs expects the binary's re-export
#[path = "../../src/bin/herder_native_stdio/scoped_profile.rs"]
mod scoped_profile;
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
};
use std::{
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

mod ahap_isolation;
mod ahap_public;
mod authority_store;
mod codex_links;
mod opencode_messages;
mod opencode_wait;
mod owner_launcher;
mod recovery_flow;
mod sdk_profiles;
mod support;

use recovery_flow::*;
use support::*;

#[path = "../connector/contract.rs"]
mod connector_contract;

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

#[test]
fn owner_enrolls_exact_existing_chat_and_revokes_profile_membership_without_native_writes() {
    use std::io::{BufRead, BufReader, Write};
    let f = Fixture::new();
    f.migrate_v4();
    let script = f.root.join("existing-adapter.py");
    fs::write(&script,r#"import json,os,sys
home=os.environ['HOME']; native='chatgpt::native~conversation'
for line in sys.stdin:
 r=json.loads(line);m=r['method'];p=r.get('params',{})
 with open(os.path.join(home,'native-methods'),'a') as out:out.write(m+'\n')
 if m=='initialize':v={'harness':'chatgpt','capabilities':{'methods':['init','createSession','sendMessage','getSession','getSessionMessages','listSessions'],'deliveryModes':['queue']}}
 elif m=='init':v=None
 elif m=='listSessions':v=[{'id':native,'harness':'chatgpt','status':'idle','cwd':home,'needsPermission':False}]
 elif m=='getSession':
  assert p['id']==native
  v={'id':native,'harness':'chatgpt','status':'idle','cwd':home,'needsPermission':False}
 elif m=='getSessionMessages':
  assert p['id']==native
  v=[{'id':'human','role':'user','text':'existing request'},{'id':'answer','role':'assistant','text':'existing answer'}]
 else:raise Exception('native writes forbidden in enrollment acceptance: '+m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o600)).unwrap();
    let mut profile = serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
        "kind":"chatgpt","principal":"owner","node":"node","instance":"chatgpt-existing",
        "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":script,
        "code_home":f.root,"cwd":f.root,"ahap_env":{"AHAP_BROWSER_ACCOUNT_SCOPE":"b".repeat(64)},
        "existing_sessions":[{"request_key":"approve-existing","native_session_id":"chatgpt::native~conversation","account_scope":"b".repeat(64)}]
    }});
    fs::write(&f.profile, profile.to_string()).unwrap();
    let binary = env!("CARGO_BIN_EXE_herder_native_stdio");
    let enroll = || {
        Command::new(binary)
            .args(["--enroll-existing-owner-profile"])
            .arg(&f.profile)
            .args(["--request-key", "approve-existing"])
            .output()
            .unwrap()
    };
    let first = enroll();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(receipt["provenance"], "owner-explicit-existing-session");
    let second = enroll();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(
        receipt,
        serde_json::from_slice::<serde_json::Value>(&second.stdout).unwrap()
    );
    let session = receipt["session_ref"].as_str().unwrap();
    let read = |expected_visible: bool| {
        let mut child = Command::new(binary)
            .env_remove("CODEX_THREAD_ID")
            .arg("--trusted-owner-profile")
            .arg(&f.profile)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let meta = serde_json::json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},"io.modelcontextprotocol/clientInfo":{"name":"enrollment-fixture","version":"1"}});
        let mut call = |id: u64, name: &str, args: serde_json::Value| {
            writeln!(input,"{}",serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"_meta":meta,"name":name,"arguments":args}})).unwrap();
            input.flush().unwrap();
            let mut line = String::new();
            assert!(
                output.read_line(&mut line).unwrap() > 0,
                "owner core exited before reply"
            );
            serde_json::from_str::<serde_json::Value>(&line).unwrap()
        };
        let adoption = call(
            0,
            "session_register",
            serde_json::json!({"instance_ref":"chatgpt-existing",
            "native_session_id":"chatgpt::native~conversation","request_key":"public-adopt-enrolled"}),
        );
        assert_eq!(adoption["result"]["isError"], true, "{adoption}");
        assert_eq!(
            adoption["result"]["structuredContent"]["code"], "session_provenance_unavailable",
            "{adoption}"
        );
        let list = call(
            1,
            "session_list",
            serde_json::json!({"instance_ref":"chatgpt-existing"}),
        );
        assert_eq!(
            list["result"]["structuredContent"]["sessions"]
                .as_array()
                .unwrap()
                .len(),
            usize::from(expected_visible),
            "{list}"
        );
        let messages = call(
            2,
            "session_messages",
            serde_json::json!({"session_ref":session}),
        );
        if expected_visible {
            assert_eq!(
                messages["result"]["structuredContent"]["page"]["messages"][0]["text"],
                "existing request",
                "{messages}"
            );
        } else {
            assert_eq!(messages["result"]["isError"], true, "{messages}");
        }
        drop(input);
        assert!(child.wait().unwrap().success());
    };
    read(true);
    profile["owner"]["existing_sessions"] = serde_json::json!([]);
    fs::write(&f.profile, profile.to_string()).unwrap();
    read(false);
    let log = fs::read_to_string(f.root.join("native-methods")).unwrap();
    assert!(
        !log.lines()
            .any(|method| matches!(method, "createSession" | "sendMessage")),
        "{log}"
    );
    assert_eq!(
        Connection::open(&f.db)
            .unwrap()
            .query_row("SELECT count(*) FROM session_bindings", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

fn all_approved_enrollment_fixture() -> Fixture {
    let f = Fixture::new();
    f.migrate_v4();
    let script = f.root.join("batch-existing-adapter.py");
    fs::write(&script, r#"import json,os,sys,time
home=os.environ['HOME']
natives=['chatgpt::batch-one','chatgpt::batch-two','chatgpt::batch-three']
for line in sys.stdin:
 r=json.loads(line);m=r['method'];p=r.get('params',{})
 with open(os.path.join(home,'native-methods'),'a') as out:out.write(m+':'+p.get('id','')+'\n')
 if m=='initialize':v={'harness':'chatgpt','capabilities':{'methods':['init','createSession','sendMessage','getSession','getSessionMessages','listSessions'],'deliveryModes':['queue']}}
 elif m=='init':v=None
 elif m=='listSessions':v=[{'id':n,'harness':'chatgpt','status':'idle','cwd':home,'needsPermission':False} for n in natives]
 elif m=='getSession':
  assert p['id'] in natives
  if p['id']==natives[1] and os.path.exists(os.path.join(home,'pause-second')):
   started=time.monotonic()
   while not os.path.exists(os.path.join(home,'continue-second')):
    if time.monotonic()-started>20:raise Exception('fixture continuation timeout')
    time.sleep(0.01)
  v={'id':p['id'],'harness':'chatgpt','status':'idle','cwd':home,'needsPermission':False}
  if p['id']==natives[1] and os.path.exists(os.path.join(home,'refuse-second')):v['id']='chatgpt::different'
 else:raise Exception('native writes forbidden in batch enrollment: '+m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o600)).unwrap();
    let approvals = ["one", "two", "three"].map(|name| {
        serde_json::json!({
            "request_key":format!("approve-{name}"),
            "native_session_id":format!("chatgpt::batch-{name}"),
            "account_scope":"b".repeat(64),
        })
    });
    let profile = serde_json::json!({
        "database":f.db, "gate":f.gate, "generation":"generation",
        "owner":{
            "kind":"chatgpt", "principal":"owner", "node":"node", "instance":"chatgpt-existing",
            "executable":fs::canonicalize("/usr/bin/python3").unwrap(), "ahap_script":script,
            "code_home":f.root, "cwd":f.root,
            "ahap_env":{"AHAP_BROWSER_ACCOUNT_SCOPE":"b".repeat(64)},
            "existing_sessions":approvals,
        },
    });
    fs::write(&f.profile, profile.to_string()).unwrap();
    f
}

fn all_approved_receipts(bytes: &[u8]) -> Vec<serde_json::Value> {
    std::str::from_utf8(bytes)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn run_all_approved(f: &Fixture) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--enroll-existing-owner-profile")
        .arg(&f.profile)
        .arg("--all-approved")
        .output()
        .unwrap()
}

#[test]
fn owner_enroll_all_reuses_one_adapter_keeps_per_entry_reads_and_exact_replay() {
    let f = all_approved_enrollment_fixture();
    let first = run_all_approved(&f);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let receipts = all_approved_receipts(&first.stdout);
    assert_eq!(receipts.len(), 3);
    for (receipt, name) in receipts.iter().zip(["one", "two", "three"]) {
        assert_eq!(receipt["request_key"], format!("approve-{name}"));
        assert_eq!(
            receipt["native_session_id"],
            format!("chatgpt::batch-{name}")
        );
        assert_eq!(receipt["provenance"], "owner-explicit-existing-session");
    }
    let first_calls = fs::read_to_string(f.root.join("native-methods")).unwrap();
    let expected = [
        "initialize:",
        "init:",
        "listSessions:",
        "getSession:chatgpt::batch-one",
        "listSessions:",
        "getSession:chatgpt::batch-two",
        "listSessions:",
        "getSession:chatgpt::batch-three",
    ];
    assert_eq!(first_calls.lines().collect::<Vec<_>>(), expected);
    let second = run_all_approved(&f);
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(all_approved_receipts(&second.stdout), receipts);
    let calls = fs::read_to_string(f.root.join("native-methods")).unwrap();
    assert_eq!(calls.lines().collect::<Vec<_>>(), expected.repeat(2));
    assert_eq!(
        Connection::open(&f.db)
            .unwrap()
            .query_row("SELECT count(*) FROM session_bindings", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        3
    );
}

#[test]
fn owner_enroll_all_stops_on_first_error_and_resumes_without_duplicate_binding() {
    let f = all_approved_enrollment_fixture();
    fs::write(f.root.join("refuse-second"), b"fixture").unwrap();
    let failed = run_all_approved(&f);
    assert!(!failed.status.success());
    let prior = all_approved_receipts(&failed.stdout);
    assert_eq!(prior.len(), 1);
    assert_eq!(prior[0]["request_key"], "approve-one");
    let calls = fs::read_to_string(f.root.join("native-methods")).unwrap();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        [
            "initialize:",
            "init:",
            "listSessions:",
            "getSession:chatgpt::batch-one",
            "listSessions:",
            "getSession:chatgpt::batch-two",
        ]
    );
    assert_eq!(
        Connection::open(&f.db)
            .unwrap()
            .query_row("SELECT count(*) FROM session_bindings", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    fs::remove_file(f.root.join("refuse-second")).unwrap();
    let resumed = run_all_approved(&f);
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let after = all_approved_receipts(&resumed.stdout);
    assert_eq!(after.len(), 3);
    assert_eq!(after[0], prior[0]);
    assert_eq!(
        Connection::open(&f.db)
            .unwrap()
            .query_row("SELECT count(*) FROM session_bindings", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        3
    );
}

#[test]
fn owner_enroll_all_rejects_mixed_selectors_and_empty_approval_before_adapter_open() {
    let f = all_approved_enrollment_fixture();
    for args in [
        vec!["--all-approved", "--request-key", "approve-one"],
        vec!["--request-key", "approve-one", "--all-approved"],
        vec!["--all-approved", "--all-approved"],
        vec!["--request-key", "not-approved"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg("--enroll-existing-owner-profile")
            .arg(&f.profile)
            .args(args)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(!f.root.join("native-methods").exists());
    }
    let mut profile: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&f.profile).unwrap()).unwrap();
    profile["owner"]["existing_sessions"] = serde_json::json!([]);
    fs::write(&f.profile, profile.to_string()).unwrap();
    let result = run_all_approved(&f);
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(!f.root.join("native-methods").exists());
    assert_eq!(
        Connection::open(&f.db)
            .unwrap()
            .query_row("SELECT count(*) FROM session_bindings", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn owner_enroll_all_flushes_receipt_before_later_native_verification_completes() {
    use std::io::{BufRead, BufReader, Read};
    use std::sync::mpsc;
    use std::time::Duration;
    let f = all_approved_enrollment_fixture();
    fs::write(f.root.join("pause-second"), b"fixture").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--enroll-existing-owner-profile")
        .arg(&f.profile)
        .arg("--all-approved")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut output = BufReader::new(stdout);
        let mut line = String::new();
        let result = output.read_line(&mut line);
        send.send((result, line, output)).unwrap();
    });
    // The second getSession cannot finish until this test observes the first
    // receipt. Bound failure and release the fixture before any assertion.
    let first = receive.recv_timeout(Duration::from_secs(10));
    fs::write(f.root.join("continue-second"), b"fixture").unwrap();
    let completion = child.wait_with_output().unwrap();
    let (read, line, mut output) = first.expect("first confirmed receipt was not flushed");
    assert!(read.unwrap() > 0);
    assert!(
        completion.status.success(),
        "{}",
        String::from_utf8_lossy(&completion.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(receipt["request_key"], "approve-one");
    let mut remaining = Vec::new();
    output.read_to_end(&mut remaining).unwrap();
    assert_eq!(all_approved_receipts(&remaining).len(), 2);
    reader.join().unwrap();
}

#[test]
fn native_codex_primary_dispatches_resources_and_preserves_advisory_fail_open() {
    use herder::{
        domain::{
            address::{Authorization, NodeRef},
            resource::{ResourceDescriptor, ResourceKind, ResourceRef, ResourceScope},
        },
        ownership::{
            manifest::{AuthorityRoute, StorageAuthority, StorageId, StorageMarker},
            resource as registry,
        },
    };
    let native = Fixture::new();
    let secondary = Fixture::new();
    native.migrate_v4();
    secondary.migrate_v4();
    let fake = native.root.join("resource-fake-codex");
    fs::write(
        &fake,
        r#"#!/usr/bin/python3
import json,os,sys
home=os.environ['CODEX_HOME']
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r:continue
 with open(os.path.join(home,'resource-native-trace'),'a') as trace:trace.write(r['method']+'\n')
 assert r['method']=='initialize',r['method']
 print(json.dumps({'id':r['id'],'result':{'codexHome':os.path.realpath(home)}}),flush=True)
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&native.profile, serde_json::json!({
        "database":native.db,"gate":native.gate,"generation":"generation","owner":{
            "kind":"codex","principal":"resource-owner","node":"local","instance":"native-primary",
            "executable":fake,"ahap_script":fake,
            "ahap_env":{"AHAP_CODEX_BIN":fake,"CODEX_HOME":native.root,"AHAP_CODEX_CWD":native.root,
                        "AGENT_HERDER_WORKLOAD_ISOLATION":"off"},
            "code_home":native.root,"cwd":native.root}
    }).to_string()).unwrap();
    let adapter = secondary.root.join("resource-fake-ahap.py");
    fs::write(&adapter, r#"import json,sys
for line in sys.stdin:
 r=json.loads(line);m=r['method']
 if m=='initialize':v={'harness':'chatgpt','capabilities':{'methods':['init','listSessions','getSession','getSessionMessages','createSession','sendMessage'],'deliveryModes':['queue']}}
 elif m=='init':v=None
 else:raise Exception('unexpected AHAP effect: '+m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#).unwrap();
    fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&secondary.profile, serde_json::json!({
        "database":secondary.db,"gate":secondary.gate,"generation":"generation","owner":{
            "kind":"chatgpt","principal":"resource-owner","node":"local","instance":"ahap-secondary",
            "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":adapter,
            "code_home":secondary.root,"cwd":secondary.root}
    }).to_string()).unwrap();
    let resources = native.root.join("resources-store");
    fs::create_dir(&resources).unwrap();
    fs::set_permissions(&resources, fs::Permissions::from_mode(0o700)).unwrap();
    let authority = StorageAuthority {
        storage_id: StorageId("native-resource-fixture".into()),
        authority_node: NodeRef("local".into()),
        root: resources.clone(),
        schema: "v1".into(),
        route: AuthorityRoute::Local,
    };
    fs::write(
        resources.join("storage.json"),
        serde_json::to_vec(&StorageMarker {
            schema: authority.schema.clone(),
            storage_id: authority.storage_id.clone(),
        })
        .unwrap(),
    )
    .unwrap();
    fs::set_permissions(
        resources.join("storage.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    // Match a provisioned installation before either native owner opens it.
    herder::application::delivery_keys::DeliveryKeyRegistry::new(authority.clone()).unwrap();
    let resource = ResourceRef("native-resource-slot".into());
    registry::register_or_update(
        &authority,
        ResourceDescriptor::new(
            resource.clone(),
            ResourceScope::Global,
            ResourceKind::Workspace,
            "fixture:native-resource".into(),
            authority.storage_id.0.clone(),
            None,
            0,
        ),
        Authorization::Authorized,
        None,
    )
    .unwrap();
    let (resource_dir, _) = authority
        .read_local_resource_marker(&resource, Authorization::Authorized)
        .unwrap();
    let config = native.root.join("process-runtime.json");
    fs::write(
        &config,
        serde_json::json!({
            "version":1,"node_ref":"local","worker":env!("CARGO_BIN_EXE_herder_process_worker"),
            "execution_root":native.root.join("executions"),"resources":authority,
            "administrators":["resource-owner"]
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    let driver = native.root.join("probe-native-resources.py");
    fs::write(&driver, r#"import fcntl,json,os,select,signal,subprocess,sys,time
from pathlib import Path
binary,primary,secondary,config,resource_dir=sys.argv[1:]
config=Path(config);resource_dir=Path(resource_dir)
compat=os.environ.get('HERDER_V1_COMPAT_BINARY')
meta={'io.modelcontextprotocol/protocolVersion':'2026-07-28','io.modelcontextprotocol/clientCapabilities':{},'io.modelcontextprotocol/clientInfo':{'name':'native-resource-fixture','version':'1'},'principal':'other-admin'}
def exercise(mode):
 env=os.environ.copy();env['HERDER_NATIVE_COMMAND']=binary
 if mode=='missing':env.pop('HERDER_PROCESS_CONFIG',None)
 else:env['HERDER_PROCESS_CONFIG']=str(config)
 p=subprocess.Popen([compat or binary,'--trusted-owner-profile',primary,'--trusted-owner-profile',secondary],env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=sys.stderr,start_new_session=True)
 pending=b'';seq=0
 def call(method,params,seconds=3):
  nonlocal pending,seq
  seq+=1
  params['_meta']={'principal':'other-admin'} if compat else meta
  p.stdin.write((json.dumps({'jsonrpc':'2.0','id':seq,'method':method,'params':params})+'\n').encode());p.stdin.flush()
  deadline=time.monotonic()+seconds
  while b'\n' not in pending:
   assert select.select([p.stdout],[],[],max(0,deadline-time.monotonic()))[0],'resource request blocked'
   data=os.read(p.stdout.fileno(),65536);assert data,'native owner exited before resource reply'
   pending+=data
  line,pending=pending.split(b'\n',1);reply=json.loads(line)
  assert reply['id']==seq,reply
  return reply
 def resource(args,seconds=3):
  args=dict(args);action=args.pop('action')
  name={'list':'resource_list','get':'resource_get','status':'resource_status','register':'resource_register','update':'resource_update','claim':'resource_claim','renew':'resource_renew','release':'resource_release','declare':'resource_declare','bind':'resource_bind','acquire':'resource_acquire','heartbeat':'resource_heartbeat','lease_release':'resource_lease_release','cancel':'resource_cancel'}[action]
  return call('tools/call',{'name':name,'arguments':args},seconds)['result']
 def value(reply):
  assert not reply.get('isError'),reply
  return reply['structuredContent']
 try:
  if compat:
   assert 'result' in call('initialize',{'protocolVersion':'2025-06-18','capabilities':{},'clientInfo':{'name':'native-resource-fixture','version':'1'}})
   p.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n');p.stdin.flush()
  listing=resource({'action':'list'})
  if mode=='missing':
   assert listing.get('isError') and listing['structuredContent']['code']=='resource_runtime_not_configured',listing
   return
  if mode=='denied':
   assert listing.get('isError'),listing
   return
  rows=value(listing)['resources'];assert len(rows)==1 and rows[0]['resource']['resource_ref']=='native-resource-slot',rows
  discovered=value(call('tools/call',{'name':'discover_instances','arguments':{}})['result'])
  assert {r['instance_ref'] for r in discovered['instances']}=={'native-primary','ahap-secondary'},discovered
  acquired=value(resource({'action':'claim','resource_ref':'native-resource-slot','purpose':'isolated wire fixture','request_key':'native-resource-claim','expires_at':'2099-01-01T00:00:00Z'}))
  assert acquired['status']=='acquired',acquired
  owner=(resource_dir/'owner.json').read_bytes()
  healthy=value(resource({'action':'get','resource_ref':'native-resource-slot'}))
  assert healthy['claim']['principal_ref']=='resource-owner',healthy
  declarations=resource_dir/'declarations.json';declarations.write_bytes(b'corrupt advisory fixture')
  degraded=value(resource({'action':'list'}))['resources'][0]
  assert degraded['claim']==healthy['claim'] and degraded['declarations_unavailable'] is True,degraded
  assert degraded['declarations']==[] and (resource_dir/'owner.json').read_bytes()==owner
  assert declarations.read_bytes()==b'corrupt advisory fixture'
  declarations.unlink()
  request={'action':'declare','resource_ref':'native-resource-slot','declaration':{'operation':'set','worktree':str(config.parent),'scope':'fixture','purpose':'advisory wire fixture','expires_at':'2099-01-01T00:00:00Z'}}
  with open(resource_dir/'declarations.lock','a+b') as lock:
   fcntl.flock(lock,fcntl.LOCK_EX)
   try:
    started=time.monotonic();busy=value(resource(request,1))
    assert time.monotonic()-started<1 and busy['status']=='unavailable' and busy['advisory'] is True,busy
    assert not declarations.exists() and (resource_dir/'owner.json').read_bytes()==owner
   finally:fcntl.flock(lock,fcntl.LOCK_UN)
  assert value(resource(request))['status']=='declared'
  assert (resource_dir/'owner.json').read_bytes()==owner
 finally:
  p.stdin.close()
  try:p.wait(timeout=2)
  except subprocess.TimeoutExpired:
   os.killpg(p.pid,signal.SIGKILL);p.wait(timeout=2)
exercise('ready')
preserved_owner=(resource_dir/'owner.json').read_bytes()
original=config.read_bytes();changed=json.loads(original);changed['administrators']=['other-admin']
try:
 config.write_text(json.dumps(changed))
 exercise('denied')
 assert (resource_dir/'owner.json').read_bytes()==preserved_owner
finally:config.write_bytes(original)
exercise('missing')
assert (resource_dir/'owner.json').read_bytes()==preserved_owner
"#).unwrap();
    let binary = std::env::var_os("HERDER_V1_CANDIDATE_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_herder_native_stdio")));
    let result = Command::new("/usr/bin/python3")
        .arg(&driver)
        .arg(binary)
        .arg(&native.profile)
        .arg(&secondary.profile)
        .arg(&config)
        .arg(&resource_dir)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let trace = fs::read_to_string(native.root.join("resource-native-trace")).unwrap();
    assert!(trace.lines().count() >= 3);
    assert!(trace.lines().all(|line| line == "initialize"), "{trace}");
}

#[test]
fn shared_database_workflow_status_wait_and_cancel_across_owners() {
    use serde_json::json;

    let fixture = Fixture::new();
    let (_server, mut open_code, session_ref) = start_opencode_fixture(&fixture);
    let saved = call_opencode_fixture(
        &mut open_code.0,
        "workflow_save",
        json!({
            "instance_ref":"native-opencode", "name":"fixture", "source":"export default async function main() { return 'done'; }"
        }),
    );
    assert_eq!(saved["workflow"]["name"], "fixture", "{saved}");
    let standalone_run = call_opencode_fixture(
        &mut open_code.0,
        "workflow_run",
        json!({"instance_ref":"native-opencode", "name":"fixture", "args":{"instance":"native-opencode"}}),
    );
    let standalone_id = standalone_run["run_id"].as_str().unwrap();
    let ended = call_opencode_fixture(
        &mut open_code.0,
        "wait_await",
        json!({"target":{"kind":"workflow_run","run_id":standalone_id}, "timeout_ms":5000}),
    );
    assert_eq!(ended["run_state"], "completed", "{ended}");
    stop_opencode_fixture_owner(open_code);
    let codex_path = fixture.root.join("codex.json");
    let mut codex = codex_fixture_profile(&fixture, "workflow-fixture");
    codex["owner"]["principal"] = json!("owner");
    fs::write(&codex_path, codex.to_string()).unwrap();
    fs::set_permissions(&codex_path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut owner = FixtureChild(
        Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg("--trusted-owner-profile")
            .arg(&fixture.profile)
            .arg("--trusted-owner-profile")
            .arg(&codex_path)
            .env("HERDER_PROCESS_CONFIG", &fixture.config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    for (instance, other) in [
        ("codex-test", "native-opencode"),
        ("native-opencode", "codex-test"),
    ] {
        let run = if instance == "native-opencode" {
            standalone_run.clone()
        } else {
            call_opencode_fixture(
                &mut owner.0,
                "workflow_run",
                json!({"instance_ref":instance, "name":"fixture", "args":{"instance":instance}}),
            )
        };
        let id = run["run_id"].as_str().unwrap_or_else(|| panic!("{run}"));
        let foreign = call_opencode_fixture(
            &mut owner.0,
            "workflow_status",
            json!({
                "instance_ref":other, "run_id":id
            }),
        );
        assert_eq!(foreign["run"]["id"], id, "{foreign}");
        let reply = call_opencode_fixture(
            &mut owner.0,
            "wait_await",
            json!({
                "target":{"kind":"workflow_run","run_id":id}, "timeout_ms":"5000"
            }),
        );
        assert_eq!(reply["status"], "ended", "{reply}");
        assert_eq!(reply["run_id"], id);
        assert_eq!(reply["run_state"], "completed", "{reply}");
        if instance == "codex-test" {
            let armed = call_opencode_fixture(
                &mut owner.0,
                "wait_register",
                json!({"session_ref":session_ref, "request_key":"shared-workflow-wait",
                    "kind":{"kind":"workflow_run","run_id":id}, "wake_message":"workflow done"}),
            );
            assert_eq!(armed["status"], "armed", "{armed}");
        }
    }
    let saved = call_opencode_fixture(
        &mut owner.0,
        "workflow_save",
        json!({"instance_ref":"codex-test", "name":"pending", "source":
            "export default async function main() { await sleep(30000); }"}),
    );
    assert_eq!(saved["workflow"]["name"], "pending", "{saved}");
    let run = call_opencode_fixture(
        &mut owner.0,
        "workflow_run",
        json!({"instance_ref":"codex-test", "name":"pending", "args":{}}),
    );
    let id = run["run_id"].as_str().unwrap_or_else(|| panic!("{run}"));
    let cancel = call_opencode_fixture(
        &mut owner.0,
        "job_cancel",
        json!({"instance_ref":"native-opencode", "jobId":id}),
    );
    assert_eq!(cancel["job"]["id"], id, "{cancel}");
    assert!(
        matches!(
            cancel["job"]["state"].as_str(),
            Some("cancelling" | "cancelled")
        ),
        "{cancel}"
    );
    let unknown = call_opencode_fixture(
        &mut owner.0,
        "wait_await",
        json!({
            "target":{"kind":"workflow_run","run_id":"missing"}, "timeout_ms":500
        }),
    );
    assert_eq!(unknown["code"], "instance_or_session_required", "{unknown}");
    let wake = fixture.root.join("wake-submissions");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while !wake.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    assert_eq!(
        fs::read_to_string(wake).unwrap(),
        "ses_Interrupted synthetic-queue\n"
    );
    stop_opencode_fixture_owner(owner);
}

#[test]
fn isolated_owner_reads_job_after_restart() {
    use herder::application::automation_jobs::{JobRegistry, JobState};
    let fixture = Fixture::new();
    let profile = codex_fixture_profile(&fixture, "automation-fixture");
    fs::write(&fixture.profile, profile.to_string()).unwrap();
    let binary = fixture.root.join("herder-installed");
    fs::copy(env!("CARGO_BIN_EXE_herder_native_stdio"), &binary).unwrap();
    let jobs = JobRegistry::open(JobRegistry::owner_path(
        &fixture.db,
        "local-owner",
        "local",
        "codex-test",
    ))
    .unwrap();
    let job = jobs.start("session-convert", "fixture-key", None).unwrap();
    jobs.update(&job.id, |record| {
        record.state = JobState::Completed;
        record.result = Some(serde_json::json!({"receipt":"fixture-terminal"}));
    })
    .unwrap();
    drop(jobs);
    for _ in 0..2 {
        use std::io::Write;
        let mut child = Command::new(&binary)
            .arg("--trusted-owner-profile")
            .arg(&fixture.profile)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let request = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}},
            "name":"job_get","arguments":{"jobId":job.id}
        }});
        writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        let response: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(
            response["result"]["structuredContent"]["job"]["result"]["receipt"], "fixture-terminal",
            "{response}"
        );
    }
}

#[test]
fn coordination_wired_stdio_reads_shared_state_after_restart() {
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader, Write};

    let a = Fixture::new();
    let b = Fixture::new();
    let database = a.root.join("coordination.sqlite");
    let nested = a.root.join("nested");
    fs::create_dir(&nested).unwrap();
    let start = |fixture: &Fixture, session: &str, cwd: &std::path::Path| {
        fixture.migrate_v4();
        let adapter = fixture.root.join("coord-adapter.py");
        fs::write(&adapter, r#"import json, sys
for line in sys.stdin:
    request = json.loads(line)
    if request['method'] == 'initialize':
        value = {'harness':'chatgpt','capabilities':{'methods':['init','getSession','getSessionMessages','sendMessage'],'deliveryModes':['queue']}}
    elif request['method'] == 'init':
        value = None
    else:
        raise RuntimeError('coordination must not call the adapter')
    print(json.dumps({'jsonrpc':'2.0','id':request['id'],'result':value}),flush=True)
"#).unwrap();
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&fixture.profile, json!({
            "database":fixture.db,"gate":fixture.gate,"generation":"generation","owner":{
                "kind":"chatgpt","principal":session,"node":"node","instance":"coord-browser",
                "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":adapter,
                "code_home":fixture.root,"cwd":cwd,"ahap_env":{"AHAP_BROWSER_ACCOUNT_SCOPE":"b".repeat(64)},
                "caller_session":{"hostId":"node","harness":"chatgpt","nativeSessionId":session}
            }
        }).to_string()).unwrap();
    };
    start(&a, "owner-a", &a.root);
    start(&b, "owner-b", &nested);
    let run = |fixture: &Fixture, calls: &[(&str, Value)]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg("--trusted-owner-profile")
            .arg(&fixture.profile)
            .env("AGENT_HERDER_COORDINATION_DB", &database)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut values = Vec::new();
        for (id, (name, args)) in calls.iter().enumerate() {
            writeln!(input,"{}",json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                "name":name,"arguments":args,"_meta":{
                    "io.modelcontextprotocol/protocolVersion":"2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities":{},
                    "io.modelcontextprotocol/clientInfo":{"name":"coord-wired-test","version":"1"}
                }
            }})).unwrap();
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            let response: Value = serde_json::from_str(&line)
                .unwrap_or_else(|_| panic!("empty or invalid owner response"));
            assert_eq!(response["result"]["isError"], false, "{response}");
            values.push(response["result"]["structuredContent"].clone());
        }
        drop(input);
        assert!(child.wait().unwrap().success());
        values
    };
    let written = run(
        &a,
        &[
            (
                "coordination_note_create",
                json!({"kind":"info","cwd":a.root,"message":"shared","authorSessionId":"owner-a"}),
            ),
            (
                "project_memory_write",
                json!({"project":"coord","ifMatch":0,"text":"saved"}),
            ),
        ],
    );
    let read = run(
        &b,
        &[
            ("coordination_note_list", json!({"cwd":nested})),
            ("project_memory_read", json!({"project":"coord"})),
        ],
    );
    assert_eq!(read[0]["notes"], json!([written[0]["note"]]));
    assert_eq!(read[1], json!({"ok":true,"revision":1,"text":"saved"}));
}

#[test]
fn trusted_extra_owner_profiles_open() {
    let fixture = Fixture::new();
    let executable = fs::canonicalize("/usr/bin/true").unwrap();
    for kind in [
        "qoder",
        "hermes",
        "fast-agent",
        "minimax",
        "minimax-code",
        "acp",
        "external-ahap",
        "external",
    ] {
        let profile = serde_json::json!({"database":fixture.db,"gate":fixture.gate,"generation":"generation",
            "owner":{"kind":kind,"principal":"qa","node":"local","instance":"qa","executable":executable,
            "code_home":fixture.root,"cwd":fixture.root}});
        fs::write(&fixture.profile, profile.to_string()).unwrap();
        assert!(
            scoped_profile::open_owner(&fixture.profile)
                .unwrap()
                .owner
                .is_extra_harness(),
            "{kind}"
        );
    }
}

#[test]
#[ignore = "requires a disposable persisted real Codex thread"]
fn real_codex_owner_archive_and_filtered_readback() {
    use std::io::{BufRead, BufReader, Write};
    let home = PathBuf::from(std::env::var_os("HERDER_ARCHIVE_QA_HOME").unwrap());
    let native = std::env::var("HERDER_ARCHIVE_QA_THREAD").unwrap();
    let f = Fixture::new();
    f.migrate_v4();
    let executable = fs::canonicalize("/home/roomhacker/.opencodex/bin/codex").unwrap();
    fs::write(
        &f.profile,
        serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
            "kind":"codex","principal":"archive-qa","node":"local","instance":"codex-qa",
            "executable":executable,"code_home":home,"cwd":home
        }})
        .to_string(),
    )
    .unwrap();
    let binary = std::env::var_os("HERDER_V1_CANDIDATE_BINARY")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_herder_native_stdio").into());
    let mut child = Command::new(binary)
        .arg("--trusted-owner-profile")
        .arg(&f.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let meta = serde_json::json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}});
    let mut call = |id, name, args: serde_json::Value| {
        writeln!(input,"{}",serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"_meta":meta,"name":name,"arguments":args}})).unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        println!("QA {id} {value}");
        assert_eq!(value["result"]["isError"], false, "{value}");
        value["result"]["structuredContent"].clone()
    };
    let registered = call(
        1,
        "session_register",
        serde_json::json!({"instance_ref":"codex-qa","native_session_id":native,"request_key":"archive-qa-register"}),
    );
    let session = registered["session_ref"].as_str().unwrap();
    let before = call(
        2,
        "session_list",
        serde_json::json!({"node_ref":"local","instance_ref":"codex-qa","scope":"all"}),
    );
    assert!(
        before["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["session_ref"] == session)
    );
    let archive = call(
        3,
        "session_archive",
        serde_json::json!({"session_ref":session,"request_key":"archive-qa-once"}),
    );
    assert_eq!(archive["archived"], true);
    let again = call(
        4,
        "session_archive",
        serde_json::json!({"session_ref":session,"request_key":"archive-qa-once"}),
    );
    assert_eq!(again, archive);
    let after = call(
        5,
        "session_list",
        serde_json::json!({"node_ref":"local","instance_ref":"codex-qa","scope":"all"}),
    );
    assert!(
        !after["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["session_ref"] == session)
    );
    let archived = call(
        6,
        "session_list",
        serde_json::json!({"node_ref":"local","instance_ref":"codex-qa","scope":"all","archived":true}),
    );
    assert!(
        archived["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["session_ref"] == session && row["archived"] == true)
    );
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn codex_cloud_mcp_callback_survives_restart() {
    use serde_json::{Value, json};
    use std::{
        io::{BufRead, BufReader, Write},
        time::{Duration, Instant},
    };

    let fixture = codex_cloud_owner_fixture();
    let config_home = fixture.root.join("config");
    let config_dir = config_home.join("agent-herder");
    let second_home = fixture.root.join("account2");
    let registry = config_dir.join("codex-cloud-accounts.json");
    fs::create_dir_all(config_dir).unwrap();
    fs::create_dir(&second_home).unwrap();
    fs::write(
        &registry,
        json!([{"name":"account2","codexHome":second_home}]).to_string(),
    )
    .unwrap();

    let codex = fixture.root.join("fake-codex");
    let claude = fixture.root.join("fake-claude");
    for (path, script) in [
        (
            &codex,
            r#"#!/bin/sh
[ "$1" = cloud ] || exit 81
case "${CODEX_HOME##*/}" in
  .codex) account=default; count=3; id=aaaaaaaa ;;
  account2) account=account2; count=2; id=bbbbbbbb ;;
  *) exit 82 ;;
esac
if [ "$#" = 1 ]; then
  printf 'auth: mode=ChatGPT account_id=%s-fixture-private-tail\n' "$id" > error.log
  if [ "${GIT_CONFIG_COUNT:-0}" = 1 ]; then
    [ "$GIT_CONFIG_VALUE_0" = https://github.com/owner/project ] || exit 86
    if [ "$account" = default ] && [ -f "$CLOUD_FIXTURE/default-unknown" ]; then
      exit 1
    fi
    printf 'env: by-repo returned 1 env(s) for owner/project\nenv.select: autodetected id=env_%s label=Project\n' "$account" >> error.log
  fi
  printf 'env_tui: global list -> %d envs\n' "$count" >&2
  exit 0
fi
cd "$CLOUD_FIXTURE" || exit 82
case "$2" in
  exec)
    { [ "$3" = "--env=env_$account" ] || { [ "$account" = default ] && [ "$3" = "--env=owner/project" ]; }; } &&
      [ "$4" = --branch=main ] &&
      [ "$5" = --attempts=2 ] && [ "$6" = -- ] && [ "$7" = "Tiny test" ] || exit 83
    echo "$account" >> submissions
    if [ "$account" = default ]; then
      if [ -f unconfirmed ]; then
        printf 'connection closed\n' >&2
      else
        printf 'Error: 429 Too Many Requests\n' >&2
      fi
      exit 1
    fi
    printf 'https://chatgpt.com/codex/tasks/task_fixture\n' ;;
  status)
    [ "$3" = task_fixture ] && [ "$account" = account2 ] || exit 84
    echo poll >> polls
    if [ -f terminal ]; then
      printf '[READY] Tiny test\nfixture • just now • +1/-0 • 1 file\n'
    else
      printf 'simulated network error\n' >&2
      exit 1
    fi ;;
  diff)
    [ "$3" = task_fixture ] && [ "$account" = account2 ] || exit 87
    printf 'diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1 +1,2 @@\n base\n+hello\n' ;;
  *) exit 85 ;;
esac
"#,
        ),
        (
            &claude,
            r#"#!/bin/sh
[ "$1" = -p ] && [ "$2" = --cloud ] && [ "$3" = session_fixture ] || exit 91
printf '%s\n' "$6" >> "$CLOUD_FIXTURE/callbacks"
printf '{"ok":true,"session_id":"session_fixture"}\n'
"#,
        ),
    ] {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let start = || {
        Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg("--trusted-owner-profile")
            .arg(&fixture.profile)
            .env("HOME", &fixture.root)
            .env("XDG_CONFIG_HOME", &config_home)
            .env("HERDER_CODEX_CLOUD_CLI", &codex)
            .env("HERDER_CLAUDE_WEB_CLI", &claude)
            .env("HERDER_CLAUDE_WEB_CONFIG_DIR", &fixture.root)
            .env("CLOUD_FIXTURE", &fixture.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut child = start();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut send = |id, method, params: Value| {
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(child.stdin.as_mut().unwrap(), "{request}").unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    };
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{}});
    let listing = send(1, "tools/list", json!({"_meta":meta}));
    assert!(
        listing["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "session_create_cloud"),
        "{listing}"
    );
    let listed = send(
        2,
        "tools/call",
        json!({
            "_meta":meta, "name":"account_list", "arguments":{}
        }),
    );
    assert_eq!(
        listed["result"]["structuredContent"]["accounts"],
        json!([
            {"name":"default","accountIdPrefix":"aaaaaaaa","environmentCount":3},
            {"name":"account2","accountIdPrefix":"bbbbbbbb","environmentCount":2}
        ]),
        "{listed}"
    );
    let launch_args = json!({
        "repo":"https://github.com/owner/project.git", "branch":"main", "attempts":2,
        "prompt":"Tiny test", "name":"cloud test",
        "sender":{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_fixture"}
    });
    let mut launch = |id, arguments| {
        send(
            id,
            "tools/call",
            json!({
                "_meta":meta, "name":"session_create_cloud", "arguments":arguments
            }),
        )
    };
    let mut explicit = launch_args.clone();
    explicit["account"] = json!("default");
    let unknown_marker = fixture.root.join("default-unknown");
    fs::write(&unknown_marker, "").unwrap();
    let rejected = launch(3, explicit);
    fs::remove_file(unknown_marker).unwrap();
    assert_eq!(
        rejected["result"]["structuredContent"]["code"], "cloud_account_quota_exhausted",
        "{rejected}"
    );

    fs::write(fixture.root.join("unconfirmed"), "").unwrap();
    let unknown = launch(4, launch_args.clone());
    assert_eq!(
        unknown["result"]["structuredContent"]["effect"], "unknown",
        "{unknown}"
    );
    fs::remove_file(fixture.root.join("unconfirmed")).unwrap();
    assert_eq!(
        fs::read_to_string(fixture.root.join("submissions")).unwrap(),
        "default\ndefault\n"
    );

    let launched = launch(5, launch_args);
    assert_eq!(
        launched["result"]["structuredContent"]["taskId"], "task_fixture",
        "{launched}"
    );
    assert_eq!(
        launched["result"]["structuredContent"]["account"], "account2",
        "{launched}"
    );
    assert_eq!(
        fs::read_to_string(fixture.root.join("submissions")).unwrap(),
        "default\ndefault\ndefault\naccount2\n"
    );
    let job = || {
        let raw = Writer::open_file(&fixture.db)
            .unwrap()
            .get_setting("codex-cloud-v1", "task_fixture")
            .unwrap()
            .unwrap();
        serde_json::from_str::<Value>(&raw).unwrap()
    };
    let wait = |condition: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !condition() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(condition());
    };
    let callbacks = fixture.root.join("callbacks");
    wait(&|| job()["delay"] == 2_000);
    assert_eq!(job()["status"], "pending");
    assert!(!callbacks.exists());
    child.kill().unwrap();
    child.wait().unwrap();

    assert_eq!(job()["account"], "account2");
    fs::remove_file(registry).unwrap();
    fs::write(fixture.root.join("terminal"), "").unwrap();
    let mut child = start();
    wait(&|| job()["delivered"] == true);
    assert_eq!(job()["status"], "completed");
    child.kill().unwrap();
    child.wait().unwrap();

    let mut child = start();
    std::thread::sleep(Duration::from_millis(2400));
    child.kill().unwrap();
    child.wait().unwrap();
    let message = fs::read_to_string(callbacks).unwrap();
    assert_eq!(
        message,
        concat!(
            "[herder callback] Codex cloud test (task_fixture) outcome=completed: finished: Tiny test\n",
            "Task: https://chatgpt.com/codex/tasks/task_fixture\n",
            "Account: account2\n",
            "Diff: 1 file(s), +1/-0\n",
        )
    );
    assert_eq!(
        fs::read_to_string(fixture.root.join("polls")).unwrap(),
        "poll\npoll\n"
    );
    let outbox = Writer::open_file(&fixture.db)
        .unwrap()
        .list_settings("completion-outbox-v1", "")
        .unwrap();
    assert_eq!(outbox.len(), 1);
    let receipt: Value = serde_json::from_str(&outbox[0].1).unwrap();
    assert_eq!(receipt["finished"], true);
    assert_eq!(receipt["receipt"]["session_id"], "session_fixture");
}

fn codex_cloud_owner_fixture() -> Fixture {
    let fixture = Fixture::new();
    fixture.migrate_v4();
    fs::write(&fixture.profile, serde_json::json!({
        "database":fixture.db, "gate":fixture.gate, "generation":"generation",
        "owner":{
            "kind":"hermes", "principal":"cloud-fixture", "node":"local", "instance":"cloud-fixture",
            "executable":fs::canonicalize("/usr/bin/true").unwrap(),
            "code_home":fixture.root, "cwd":fixture.root
        }
    }).to_string()).unwrap();

    fixture
}

#[test]
#[ignore = "read-only check against the host's actual Codex Cloud accounts"]
fn codex_cloud_live_account_inventory() {
    use serde_json::{Value, json};
    use std::io::Write;

    let fixture = codex_cloud_owner_fixture();
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--trusted-owner-profile")
        .arg(&fixture.profile)
        .env_remove("HERDER_CODEX_CLOUD_CLI")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{}},
            "name":"list_codex_cloud_accounts", "arguments":{}
        }
    });
    // The stdin pipe must remain open until the MCP call has completed.
    writeln!(child.stdin.as_mut().unwrap(), "{request}").unwrap();
    let mut line = String::new();
    use std::io::BufRead;
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let response: Value = serde_json::from_str(&line).unwrap();
    let accounts = response["result"]["structuredContent"]["accounts"]
        .as_array()
        .expect("account inventory");
    assert!(!accounts.is_empty());
    for account in accounts {
        println!(
            "{} id={} environments={}",
            account["name"], account["accountIdPrefix"], account["environmentCount"]
        );
    }
}
