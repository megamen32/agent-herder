#![allow(dead_code)]
#[path = "../src/adapters/acp/mod.rs"]
mod acp;
#[path = "../src/adapters/acp/stdio.rs"]
mod stdio;
#[path = "../src/adapters/hermes/mod.rs"]
mod hermes;
use herder::domain::address::{InstanceRef, NodeRef};
use std::{path::PathBuf, process::Command, time::Duration};
fn selected() -> (Command, PathBuf, InstanceRef) {
    let dir = PathBuf::from(std::env::var_os("TEST_NATIVE_DISPOSABLE_HOME").unwrap());
    std::fs::create_dir(&dir).unwrap();
    let mut cmd = Command::new(std::env::var_os("TEST_NATIVE_BIN").unwrap());
    cmd.current_dir(&dir)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", &dir)
        .env("HERMES_HOME", &dir);
    (
        cmd,
        dir,
        InstanceRef {
            node: NodeRef("local".into()),
            instance_id: "qa".into(),
        },
    )
}
#[test]
#[ignore = "requires installed ACP agent"]
fn acp_inventory() {
    let (mut cmd, dir, instance) = selected();
    if let Ok(arg) = std::env::var("TEST_NATIVE_ARG") {
        cmd.arg(arg);
    }
    let mut reader =
        acp::AcpReader::open(instance, "qa".into(), dir, cmd, Duration::from_secs(15))
            .expect("ACP initialize");
    let result = reader.list().expect("ACP session/list");
    assert!(result["sessions"].is_array() || result["code"] == "unsupported_capability");
    println!("inventory supported={}", result["sessions"].is_array());
}
#[test]
#[ignore = "requires installed Hermes MCP"]
fn hermes_inventory() {
    let (mut cmd, _, instance) = selected();
    cmd.args(["mcp", "serve"]);
    let mut reader = hermes::HermesReader::open(instance, cmd, Duration::from_secs(20))
        .expect("Hermes MCP handshake and inventory");
    let result = reader.list().expect("conversations_list");
    assert!(result.is_object());
}

#[test]
#[ignore = "requires installed Hermes MCP"]
fn hermes_gateway_restart_readback() {
    use herder::{
        application::scoped_stop::mcp_read::ScopedMessageReader, domain::address::SessionAddress,
    };
    let (mut cmd, home, instance) = selected();
    cmd.args(["mcp", "serve"]);
    let open = || {
        let mut child = Command::new(cmd.get_program());
        child
            .args(cmd.get_args())
            .current_dir(&home)
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("HOME", &home)
            .env("HERMES_HOME", &home);
        hermes::HermesReader::open(instance.clone(), child, Duration::from_secs(30)).unwrap()
    };
    drop(open());
    let db = rusqlite::Connection::open(home.join("state.db")).unwrap();
    db.execute_batch("BEGIN; INSERT INTO sessions(id,source,session_key,started_at) VALUES ('qa-id','local','qa-key',1); INSERT INTO messages(session_id,role,content,timestamp) VALUES ('qa-id','user','hermes-fixture',2); COMMIT;").unwrap();
    drop(db);
    let mut address = SessionAddress {
        instance: instance.clone(),
        native_session_id: "qa-key".into(),
    };
    let page = open().read_messages(&address).unwrap();
    assert_eq!(page["messages"][0]["text"], "hermes-fixture");
    assert_eq!(page["complete"], false);
    let mut restarted = open();
    assert_eq!(restarted.read_messages(&address).unwrap(), page);
    address.instance.instance_id = "wrong".into();
    assert!(restarted.read_messages(&address).is_err());
}
