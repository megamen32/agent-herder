//! Stdio smoke for the combined ZCode AHAP binary: the Writer methods are advertised
//! with synthetic queue delivery, and a write is denied while the lease journal is not
//! Rust-owned. The fake native server and the driver are shared in `support/zcode_fake.rs`.
#[path = "support/zcode_fake.rs"]
mod zcode_fake;

use serde_json::json;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};
use zcode_fake::*;

#[test]
fn writer_methods_are_advertised_and_denied_without_a_rust_lease() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = dir.path().join("work");
    let state = dir.path().join("leases");
    for path in [&home, &cwd, &state] {
        std::fs::create_dir(path).unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_zcode_ahap"))
        .env_clear()
        .env("AHAP_VERSION", "0.1")
        .env("AHAP_HARNESS", "zcode")
        .env("AHAP_ZCODE_TRANSPORT", "official-server")
        .env("HOME", &home)
        .env("AHAP_ZCODE_CWD", &cwd)
        .env("AHAP_ZCODE_STATE_DIR", &state)
        .env("AHAP_ZCODE_LEASE_GENERATION", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut call = |request: serde_json::Value| -> serde_json::Value {
        writeln!(stdin, "{request}").unwrap();
        stdin.flush().unwrap();
        serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap()
    };

    let init = call(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"zcode","ahapVersion":"0.1"}}));
    let caps = &init["result"]["capabilities"];
    assert_eq!(caps["deliveryModes"], json!(["queue", "sync", "steer"]));
    let methods = caps["methods"].as_array().unwrap();
    for method in ["sendMessage", "cancelTurn", "getMessageAdmission", "createSession", "listSessions"] {
        assert!(methods.contains(&json!(method)), "{method}");
    }
    let ready = call(json!({"jsonrpc":"2.0","id":2,"method":"init","params":{}}));
    assert!(ready.get("error").is_none(), "{ready}");
    let denied = call(json!({"jsonrpc":"2.0","id":3,"method":"sendMessage","params":{"id":"s1","options":{"inputId":"i1","message":"hi","queue":true}}}));
    assert_eq!(denied["error"]["code"], -32000, "{denied}");
    let bye = call(json!({"jsonrpc":"2.0","id":4,"method":"shutdown","params":{}}));
    assert!(bye.get("error").is_none(), "{bye}");
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn a_held_session_is_refused_before_any_native_call() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let sync = json!({"inputId":"i1","message":"hi","queue":false});
    let (_, replies) = run_writer(&fixture, &[send_request(HELD, sync)]);
    let reply = &replies[0];
    assert_eq!(reply["error"]["code"], -32000, "{reply}");
    assert!(reply["error"]["data"]["reason"].is_string(), "{reply}");
    assert_eq!(fake.connections(), 0);
}

#[test]
fn a_free_session_reaches_the_native_server() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let sync = json!({"inputId":"i1","message":"hi","queue":false});
    let _ = run_writer(&fixture, &[send_request(FREE, sync)]);
    // Capability POST plus the authenticated WebSocket upgrade: the native transport was
    // opened. The sync send itself is not the subject of this smoke test.
    assert!(fake.connections() >= 2);
}
