use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn zcode_observer_stdio_contract() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_zcode_ahap"))
        .env_clear()
        .env("AHAP_VERSION", "0.1")
        .env("AHAP_HARNESS", "zcode")
        .env("AHAP_ZCODE_TRANSPORT", "official-server")
        .env("AHAP_ZCODE_CWD", root)
        .env("HOME", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |id: u32, method: &str, params: Value| {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], id, "{reply}");
        reply.get("result").expect("AHAP error").clone()
    };

    let init = rpc(
        1,
        "initialize",
        json!({"harness":"zcode","ahapVersion":"0.1"}),
    );
    assert_eq!(init["harness"], "zcode");
    let caps = &init["capabilities"];
    let methods: Vec<&str> = caps["methods"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect();
    for required in ["init", "getSession", "listSessions", "archiveSession"] {
        assert!(
            methods.contains(&required),
            "{required} missing from {methods:?}"
        );
    }
    assert!(!methods.contains(&"getQueuedContinuationState"));
    assert!(
        caps.get("deliveryModes").is_none(),
        "no send path is served yet"
    );
    assert!(
        caps.get("quotaWait").is_none(),
        "no send path is served yet"
    );

    assert!(rpc(2, "init", json!({})).is_null());
    assert!(rpc(3, "shutdown", json!({})).is_null());
    drop(input);
    assert!(child.wait().unwrap().success());
}
