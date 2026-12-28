use super::*;
use std::time::Instant;

fn create(owner: &mut Wire, args: Value) {
    let response = owner.call("session_create", args);
    let id = task_id(&response);
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let task = owner.rpc("tasks/get", json!({"taskId": id}));
        let result = &task["result"];
        assert_eq!(result["taskId"], id, "{task}");
        if result["status"] == "completed" {
            assert_ne!(result["result"]["isError"], true, "{task}");
            return;
        }
        assert!(
            !matches!(result["status"].as_str(), Some("failed" | "cancelled"))
                && Instant::now() < deadline,
            "{task}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}


// The fixture directory is removed on drop; preserve bounded reason counts on a
// timeout, not its raw log, prompts, paths, accounts or any credentials.
fn repeat_reload_diagnostics(home: &Path) -> Vec<(&'static str, usize)> {
    let Ok(log) = fs::read_to_string(home.join("native-diag.log")) else {
        return vec![("native-diag-unavailable", 1)];
    };
    [
        "chatgpt page not loaded again",
        "chatgpt page reload scheduled",
        "chatgpt page reload outcome unknown",
        "chatgpt native op=baseline error=",
        "chatgpt native op=fill",
        "chatgpt native op=click",
        "chatgpt network script ready=false",
        "chatgpt draft kept",
    ]
    .into_iter()
    .map(|tag| (tag, log.lines().filter(|line| line.contains(tag)).count()))
    .collect()
}

#[test]
#[ignore = "requires the browser CI fixture with Playwright and Chrome"]
fn auto_continue_repeat_notifies_parent_after_exactly_one_prompt() {
    let fixture = Fixture::new();
    let home = &fixture.root;
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/native")
        .canonicalize()
        .unwrap();
    let node = Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .unwrap();
    let node = std::str::from_utf8(&node.stdout).unwrap().trim();
    let mut browser = Wire::spawn(
        Command::new(node)
            .env("HOME", home)
            .current_dir(home)
            .arg(scripts.join("browser_adapter_fixture.mjs"))
            .arg("chatgpt")
            .arg(std::env::var("FIXTURE_ORIGIN_PORT").unwrap_or_else(|_| "9222".into()))
            .arg(home)
            .arg("--repeat"),
        &home.join("browser"),
    );
    let setup = browser.rpc("setup", json!({}));
    let env = &setup["result"]["env"];
    let config = home.join("bezbrowser.json");
    write_private(&config, json!({
        "browser_id":"fixture-browser", "client_id":"herder-browser",
        "stdio_command":[node, scripts.join("fake_bezbrowser.mjs"),
            "--cdp", env["AHAP_BROWSER_CDP_WS_URL"], "--context", env["AHAP_BROWSER_CDP_CONTEXT_ID"],
            "--browser-id", "fixture-browser", "--account-id", "local-chatgpt-fixture",
            "--audit", home.join("audit.jsonl"), "--hold", "0"]
    }).to_string());
    let profile = fixture.write_profile(
        "chatgpt",
        "chat",
        Path::new(env!("CARGO_BIN_EXE_herder_native_stdio")),
        None,
        json!({
            "AHAP_BROWSER_TRANSPORT":"bezbrowser", "AHAP_BEZBROWSER_CONFIG":config,
            "AHAP_BROWSER_ACCOUNT_SCOPE":env["AHAP_BROWSER_ACCOUNT_SCOPE"]
        }),
    );
    let mut owner = Wire::spawn(
        Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .env_clear()
            .env("HOME", home)
            .env("PATH", "/bin:/usr/bin")
            .env("LANG", "C.UTF-8")
            .env("AGENT_HERDER_STALL_WATCHDOG", "auto")
            .arg("--trusted-owner-profile")
            .arg(&profile),
        &profile,
    );
    create(
        &mut owner,
        json!({"instance_ref":"chat", "request_key":"parent", "prompt":"parent", "on_complete":"none"}),
    );
    let parent = browser.rpc("snapshot", json!({}))["result"]["sends"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    create(
        &mut owner,
        json!({"instance_ref":"chat", "request_key":"child", "prompt":"17+25", "on_complete":"notify_parent",
        "sender":{"hostId":"browser-node","harness":"chatgpt","nativeSessionId":parent}}),
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let snapshot = browser.rpc("snapshot", json!({}));
        let sends = snapshot["result"]["sends"].as_array().unwrap();
        if sends.len() >= 3 {
            assert_ne!(sends[1]["id"], parent);
            assert_eq!(sends[2]["id"], sends[1]["id"]);
            assert_eq!(sends[2]["rows"][0]["text"], "продолжай");
        }
        if sends.len() >= 4 {
            assert_eq!(sends.len(), 4);
            assert_eq!(sends[3]["id"], parent);
            let callback = sends[3]["rows"][0]["text"].as_str().unwrap();
            assert!(
                callback.contains("completed") && callback.contains("E2E-OK 42"),
                "{callback}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "missing callback: {sends:?}; reload diagnostics: {:?}",
            repeat_reload_diagnostics(home)
        );
        std::thread::sleep(Duration::from_secs(1));
    }
    drop(browser.input.take());
    assert!(browser.child.wait().unwrap().success());
}
