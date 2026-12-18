use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn stdio_bridge_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("adapter.py");
    std::fs::write(
        &script,
        r#"import json,sys
for line in sys.stdin:
 r=json.loads(line)
 if r['method']=='initialize':
  result={'harness':'test','capabilities':{'methods':['listSessions','sendMessage']}}
 else:
  result={'method':r['method'],'params':r['params']}
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':result}),flush=True)
"#,
    )
    .unwrap();
    let config = dir.path().join("config.json");
    std::fs::write(&config, json!({"adapters":[{"instance_id":"test","harness":"test","executable":"/usr/bin/python3","args":[script],"cwd":dir.path()}]}).to_string()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_ahap_mcp"))
        .args(["--config", config.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut request = |id: u32, method: &str, params: Value| -> Value {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        loop {
            let mut line = String::new();
            assert!(output.read_line(&mut line).unwrap() > 0);
            let value: Value = serde_json::from_str(&line).unwrap();
            if value["id"] == id {
                break value;
            }
        }
    };
    assert_eq!(
        request(1, "initialize", json!({}))["result"]["serverInfo"]["name"],
        "herder-ahap-mcp"
    );
    assert_eq!(
        request(2, "tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        request(3, "tools/call", json!({"name":"ahap_list_adapters"}))["result"]["isError"],
        false
    );
    let tools = request(4, "tools/list", json!({}));
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 3);
    let result = request(
        5,
        "tools/call",
        json!({"name":"ahap_send_message","arguments":{"instance_id":"test","id":"session","text":"hello"}}),
    );
    let payload: Value =
        serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        payload,
        json!({"method":"sendMessage","params":{"id":"session","text":"hello"}})
    );
    drop(request);
    drop(input);
    assert!(child.wait().unwrap().success());
}
