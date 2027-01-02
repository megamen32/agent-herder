use super::*;

#[test]
#[ignore = "run exactly once in the isolated tests/native launcher after Task reconciliation review"]
fn real_sdk_owner_stdio_create_task_and_reopened_messages() {
    use std::io::{Read, Write};
    let f = Fixture::new();
    let model =
        std::env::var("HERDER_TEST_MODEL_BASE_URL").expect("isolated loopback model required");
    assert!(model.starts_with("http://127.0.0.1:") && model.ends_with("/v1"));
    let home = f.root.join("codex-home");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("config.toml"),format!("model = \"herder-test\"\nmodel_provider = \"fixture\"\n[model_providers.fixture]\nname = \"fixture\"\nbase_url = \"{model}\"\nwire_api = \"responses\"\nexperimental_bearer_token = \"fixture-only\"\n")).unwrap();
    let codex = std::env::var("HERDER_TEST_CODEX_BIN").unwrap();
    let binary = std::env::var("HERDER_OWNER_NATIVE_BINARY").unwrap();
    let probe = std::env::var("HERDER_OWNER_SDK_PROBE").unwrap();
    let profile = serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{"kind":"codex","principal":"isolated-owner","node":"isolated-node","instance":"isolated-codex","executable":codex,"code_home":home,"cwd":f.root}});
    fs::write(&f.profile, profile.to_string()).unwrap();
    let marker = format!(
        "HERDER_OWNER_INPUT_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let receipt = f.root.join("one-shot-receipt.jsonl");
    println!("OWNER_PROOF_PREPARED marker={marker} no-replay=true");
    let status = Command::new(probe)
        .arg(binary)
        .arg(&f.profile)
        .arg("isolated-codex")
        .arg(&marker)
        .arg(&receipt)
        .status()
        .unwrap();
    let evidence = fs::read_to_string(&receipt).unwrap_or_else(|_| "NO_RECEIPT_UNKNOWN".into());
    println!("OWNER_PROOF_RECEIPT {evidence}");
    let port = model
        .trim_start_matches("http://127.0.0.1:")
        .trim_end_matches("/v1")
        .parse::<u16>()
        .unwrap();
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .write_all(b"GET /_stats HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut result = String::new();
    stream.read_to_string(&mut result).unwrap();
    let body = result.split_once("\r\n\r\n").unwrap().1;
    println!("OWNER_MODEL_STATS {body}");
    assert!(
        status.success(),
        "one-shot result failed or unknown; never resend"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).unwrap()["requests"],
        1,
        "fixture must observe exactly one native model request"
    );
}

#[test]
fn trusted_opencode_profile_rejects_foreign_writable_runner() {
    let f = Fixture::new();
    let script = f.root.join("runner.js");
    fs::write(&script, "// fixture").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o666)).unwrap();
    let node = fs::canonicalize("/usr/bin/python3").unwrap();
    let profile = serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{"kind":"opencode","principal":"owner","node":"node","instance":"test","executable":node,"ahap_script":script,"ahap_base_url":"http://127.0.0.1:3456","code_home":f.root,"cwd":f.root}});
    fs::write(&f.profile, profile.to_string()).unwrap();
    assert!(scoped_profile::open_owner(&f.profile).is_err());
}

#[test]
fn trusted_owner_profiles_bind_all_v1_types_to_legacy_runners() {
    let f = Fixture::new();
    let script = f.root.join("runner.js");
    fs::write(&script, "// trusted thin adapter runner").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    for kind in ["opencode", "codex", "zcode", "chatgpt", "zai"] {
        let profile = serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
            "kind":kind,"principal":"owner","node":"node","instance":format!("{kind}-one"),
            "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":script,
            "ahap_base_url":if kind=="opencode" {Some("http://127.0.0.1:3456")}else{None},
            "ahap_env":match kind { "zcode" => serde_json::json!({"AHAP_ZCODE_TRANSPORT":"official-server","AHAP_ZCODE_CREATE_MODEL":"4cc673aa-6c6a-418b-8b91-9e601fef99f6/MiniMax-M3.1-Flash$enabled"}), "codex" => serde_json::json!({"AHAP_CODEX_MODEL":"gpt-6-luna"}), "opencode" => serde_json::json!({"AHAP_OPENCODE_MODEL":"minimax-coding-plan/MiniMax-M3.1-Flash"}), _ => serde_json::json!({}) },"code_home":f.root,"cwd":f.root}});
        fs::write(&f.profile, profile.to_string()).unwrap();
        let opened = scoped_profile::open_owner(&f.profile);
        assert!(
            opened.is_ok(),
            "{kind} must accept its trusted TypeScript runner"
        );
    }
}

#[test]
fn scriptless_browser_requires_trusted_executable_exact_binding_and_current_authority() {
    use serde_json::json;
    let f = Fixture::new();
    let executable = f.root.join("herder-browser");
    fs::copy(env!("CARGO_BIN_EXE_herder-browser"), &executable).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let env = json!({
        "AHAP_BROWSER_TRANSPORT":"direct-cdp",
        "AHAP_BROWSER_CDP_WS_URL":"ws://127.0.0.1:9222/devtools/browser/owner-fixture",
        "AHAP_BROWSER_CDP_CONTEXT_ID":"fixture-context",
        "AHAP_BROWSER_CDP_TARGET_ID":"fixture-target",
        "AHAP_BROWSER_ACCOUNT_SCOPE":"a".repeat(64),
    });
    let mut profile = json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
        "kind":"chatgpt","principal":"owner","node":"node","instance":"browser",
        "executable":executable,"code_home":f.root,"cwd":f.root,"ahap_env":env
    }});
    let accepted = |p: &serde_json::Value| {
        fs::write(&f.profile, p.to_string()).unwrap();
        scoped_profile::open_owner(&f.profile).is_ok()
    };
    for kind in ["chatgpt", "zai"] {
        profile["owner"]["kind"] = json!(kind);
        assert!(accepted(&profile));
        let mut origin_port = profile.clone();
        origin_port["owner"]["ahap_env"]["AHAP_BROWSER_CDP_ORIGIN_PORT"] = json!("9222");
        assert!(accepted(&origin_port));
        for key in env.as_object().unwrap().keys() {
            let mut missing = profile.clone();
            missing["owner"]["ahap_env"]
                .as_object_mut()
                .unwrap()
                .remove(key);
            assert!(!accepted(&missing), "{kind} accepted missing {key}");
        }
    }
    for (key, value) in [
        ("AHAP_BROWSER_TRANSPORT", "userio"),
        (
            "AHAP_BROWSER_CDP_WS_URL",
            "ws://192.0.2.1:9222/devtools/browser/foreign",
        ),
        (
            "AHAP_BROWSER_CDP_WS_URL",
            "ws://localhost:9222/devtools/page/wrong-endpoint",
        ),
        ("AHAP_BROWSER_CDP_ORIGIN_PORT", "65536"),
        ("AHAP_BROWSER_ACCOUNT_SCOPE", "wrong-scope"),
        ("AHAP_BROWSER_PAGE_ID", "1"),
        ("AHAP_BROWSER_VIBE_TARGET", "mac-mini"),
        ("AHAP_USERIO_ENDPOINT", "https://example.invalid"),
        ("HOME", "/"),
        ("AHAP_HARNESS", "chatgpt"),
    ] {
        let mut mixed = profile.clone();
        mixed["owner"]["ahap_env"][key] = json!(value);
        assert!(!accepted(&mixed), "accepted {key}");
    }
    for (field, value) in [
        ("args", json!(["--instance", "foreign"])),
        ("ahap_base_url", json!("http://localhost")),
        (
            "executable",
            json!(fs::canonicalize("/usr/bin/true").unwrap()),
        ),
    ] {
        let mut mixed = profile.clone();
        mixed["owner"][field] = value;
        assert!(!accepted(&mixed), "accepted {field}");
    }
    let mut stale = profile.clone();
    stale["generation"] = json!("stale-generation");
    assert!(!accepted(&stale));
    for mode in [0o600, 0o777] {
        fs::set_permissions(&executable, fs::Permissions::from_mode(mode)).unwrap();
        assert!(
            !accepted(&profile),
            "accepted executable with mode {mode:o}"
        );
    }
}

#[test]
fn trusted_owner_runner_rejects_process_injection_and_cross_family_environment() {
    let f = Fixture::new();
    let script = f.root.join("runner.js");
    fs::write(&script, "// trusted thin adapter runner").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    for name in [
        "NODE_OPTIONS",
        "LD_PRELOAD",
        "HOME",
        "AHAP_HARNESS",
        "AHAP_BROWSER_PAGE_ID",
    ] {
        let profile = serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
            "kind":"opencode","principal":"owner","node":"node","instance":"one",
            "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":script,
            "ahap_base_url":"http://127.0.0.1:3456","ahap_env":{name:"bad"},"code_home":f.root,"cwd":f.root}});
        fs::write(&f.profile, profile.to_string()).unwrap();
        assert!(
            scoped_profile::open_owner(&f.profile).is_err(),
            "must reject {name}"
        );
    }
}

#[test]
fn trusted_owner_codex_profile_accepts_only_exact_isolation_off() {
    let f = Fixture::new();
    let script = f.root.join("runner.js");
    fs::write(&script, "// trusted thin adapter runner").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let executable = fs::canonicalize("/usr/bin/python3").unwrap();
    let write_profile = |env: serde_json::Value, kind: &str| {
        let profile = serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
            "kind":kind,"principal":"owner","node":"node","instance":"codex-iso",
            "executable":executable,"ahap_script":script,"ahap_env":env,"code_home":f.root,"cwd":f.root}});
        fs::write(&f.profile, profile.to_string()).unwrap();
    };
    write_profile(
        serde_json::json!({"AGENT_HERDER_WORKLOAD_ISOLATION":"off"}),
        "codex",
    );
    assert!(
        scoped_profile::open_owner(&f.profile).is_ok(),
        "exact workload-isolation off opt-in must be accepted for codex"
    );
    for bad in ["on", "1", "Off", "off "] {
        write_profile(
            serde_json::json!({"AGENT_HERDER_WORKLOAD_ISOLATION":bad}),
            "codex",
        );
        assert!(
            scoped_profile::open_owner(&f.profile).is_err(),
            "must reject AGENT_HERDER_WORKLOAD_ISOLATION value {bad:?}"
        );
    }
    write_profile(
        serde_json::json!({"AGENT_HERDER_WORKLOAD_ISOLATION":"off"}),
        "zcode",
    );
    assert!(
        scoped_profile::open_owner(&f.profile).is_err(),
        "workload-isolation switch stays codex-only"
    );
}
