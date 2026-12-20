//! Stdio smoke for the combined ZCode AHAP binary: the Writer methods are advertised
//! with synthetic queue delivery, and a write is denied while the lease journal is not
//! Rust-owned. No native server runs here, so no native call can succeed.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

fn call(
    stdin: &mut impl Write,
    lines: &mut impl Iterator<Item = std::io::Result<String>>,
    request: Value,
) -> Value {
    writeln!(stdin, "{request}").unwrap();
    stdin.flush().unwrap();
    let line = lines.next().expect("reply line").expect("utf-8 reply");
    serde_json::from_str(&line).expect("json reply")
}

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

    let init = call(
        &mut stdin,
        &mut lines,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"zcode","ahapVersion":"0.1"}}),
    );
    let caps = &init["result"]["capabilities"];
    assert_eq!(caps["deliveryModes"], json!(["queue", "steer"]));
    let methods = caps["methods"].as_array().unwrap();
    for method in [
        "sendMessage",
        "cancelTurn",
        "getMessageAdmission",
        "createSession",
        "listSessions",
    ] {
        assert!(methods.contains(&json!(method)), "{method}");
    }

    let ready = call(
        &mut stdin,
        &mut lines,
        json!({"jsonrpc":"2.0","id":2,"method":"init","params":{}}),
    );
    assert!(ready.get("error").is_none(), "{ready}");

    let denied = call(
        &mut stdin,
        &mut lines,
        json!({"jsonrpc":"2.0","id":3,"method":"sendMessage","params":{"id":"s1","options":{"inputId":"i1","message":"hi","queue":true}}}),
    );
    assert_eq!(denied["error"]["code"], -32000, "{denied}");

    let bye = call(
        &mut stdin,
        &mut lines,
        json!({"jsonrpc":"2.0","id":4,"method":"shutdown","params":{}}),
    );
    assert!(bye.get("error").is_none(), "{bye}");
    drop(stdin);
    assert!(child.wait().unwrap().success());
}
