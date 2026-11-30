#[path = "../src/adapters/fast_agent/mod.rs"]
mod fast_agent;
use herder::{
    application::scoped_stop::mcp_read::ScopedMessageReader,
    domain::address::{InstanceRef, NodeRef, SessionAddress},
};
use std::{fs, path::PathBuf, process::Command};

#[test]
#[ignore = "requires installed Fast Agent CLI"]
fn installed_passthrough_session() {
    let bin = PathBuf::from(std::env::var_os("TEST_FAST_AGENT_BIN").unwrap());
    let home = PathBuf::from(std::env::var_os("TEST_FAST_AGENT_DISPOSABLE_HOME").unwrap());
    fs::create_dir(&home).unwrap();
    let run = |args: &[&str]| {
        let status = Command::new(&bin)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .current_dir(&home)
            .args(["go", "--home"])
            .arg(&home)
            .args(["--model", "passthrough", "--quiet"])
            .args(args)
            .output()
            .unwrap()
            .status;
        assert!(status.success());
    };
    run(&["--message", "hx-first"]);
    let dir = fs::read_dir(home.join("sessions"))
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| e.path().join("session.json").is_file())
        .unwrap()
        .path();
    let meta: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("session.json")).unwrap()).unwrap();
    let id = meta["session_id"].as_str().unwrap();
    run(&["--resume", id, "--message", "hx-second"]);
    let instance = InstanceRef {
        node: NodeRef("local".into()),
        instance_id: "fast-disposable".into(),
    };
    let reader = || fast_agent::FastAgentReader {
        home: home.clone(),
        instance: instance.clone(),
    };
    let mut address = SessionAddress {
        instance: instance.clone(),
        native_session_id: id.into(),
    };
    let page = reader().read_messages(&address).unwrap();
    let messages = page["messages"].as_array().unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|m| m["role"] == "user" && m["text"] == "hx-second")
            .count(),
        1
    );
    assert_eq!(messages.last().unwrap()["text"], "hx-second");
    assert_eq!(reader().read_messages(&address).unwrap(), page);
    address.instance.instance_id = "other".into();
    assert!(reader().read_messages(&address).is_err());
}
