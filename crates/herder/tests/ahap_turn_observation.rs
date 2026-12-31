#![cfg(unix)]

use herder::adapters::{
    ahap::{AhapClient, AhapConfig},
    ahap_contract::ObserveTurnResult,
};
use serde_json::{json, Value};
use std::{fs, path::Path, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const SESSION: &str = "ses_fixture";
const TURN: &str = "msg_prompt";
const ANSWER: &str = "msg_answer";

/// Same capability, selectors, result shape and assertions for both real runners.
fn assert_turn_contract(config: AhapConfig) {
    let client = AhapClient::open(config).unwrap();
    assert!(client.supports("observeTurn"));
    let observe = |turn, seen| {
        let mut params = json!({"id":SESSION});
        if let Some(turn) = turn {
            params["turnId"] = json!(turn);
        }
        if let Some(seen) = seen {
            params["lastMessageId"] = json!(seen);
        }
        let observation: ObserveTurnResult =
            serde_json::from_value(client.call("observeTurn", params).unwrap()).unwrap();
        assert_eq!(observation.session_id, SESSION);
        assert_eq!(observation.turn_id.as_deref(), turn);
        assert!(observation.observation.read_error.is_none());
        observation.observation
    };

    for selector in [None, Some(TURN)] {
        let observation = observe(selector, None);
        assert!(observation.terminal_turn);
        assert!(observation.activity.is_some());
        assert_eq!(observation.last_assistant.as_deref(), Some("The answer"));
        let answer = observation.outcome.unwrap().unwrap();
        assert_eq!(answer.message_id, ANSWER);
        assert_eq!(answer.text, "The answer");
    }
    let seen = observe(Some(TURN), Some(ANSWER));
    assert!(seen.terminal_turn);
    assert_eq!(seen.outcome, Ok(None));
    let missing = observe(Some("msg_other_turn"), None);
    assert!(!missing.terminal_turn);
    assert!(missing.last_assistant.is_none());
    assert_eq!(missing.outcome, Ok(None));
}

fn config(cwd: &Path, harness: &str, executable: &str) -> AhapConfig {
    AhapConfig {
        instance_id: "fixture".into(),
        harness: harness.into(),
        executable: executable.into(),
        args: vec![],
        cwd: cwd.into(),
        env: vec![],
        timeout: Duration::from_secs(8),
    }
}

#[test]
fn codex_app_server_turn_observation_contract() {
    let root = tempfile::tempdir().unwrap();
    // The existing app-server test convention: the absolute interpreter reads
    // canned native RPC replies from an app-server fixture in its working dir.
    fs::write(root.path().join("app-server"), r#"import json, os, sys
for line in sys.stdin:
    call = json.loads(line)
    if "id" not in call:
        continue
    method = call["method"]
    params = call["params"]
    if method == "initialize":
        result = {"codexHome": os.path.realpath(os.environ["CODEX_HOME"])}
    elif method == "thread/turns/list":
        assert params["threadId"] == "ses_fixture"
        result = {"data": [{"id": "msg_prompt", "status": "completed"}]}
    elif method == "thread/items/list":
        assert params["threadId"] == "ses_fixture" and params["turnId"] == "msg_prompt"
        result = {"data": [{"turnId": "msg_prompt", "item": {
            "id": "msg_answer", "type": "agentMessage", "phase": "final_answer", "text": "The answer"
        }}]}
    else:
        raise AssertionError(method)
    print(json.dumps({"id":call["id"], "result":result}), flush=True)
"#).unwrap();
    let mut launch = config(root.path(), "codex", env!("CARGO_BIN_EXE_codex_ahap"));
    let dir = root.path().to_str().unwrap();
    launch.args = ["/usr/bin/python3", dir, dir, "local", "fixture"]
        .map(str::to_owned)
        .to_vec();
    assert_turn_contract(launch);
}

#[tokio::test]
async fn opencode_turn_observation_contract() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut request = String::new();
            if socket.read_line(&mut request).await.unwrap() == 0 {
                continue;
            }
            let mut header = String::new();
            loop {
                header.clear();
                if socket.read_line(&mut header).await.unwrap() == 0 || header == "\r\n" {
                    break;
                }
            }
            let reply = match request.split_whitespace().take(2).collect::<Vec<_>>().as_slice() {
                ["GET", "/openapi.json"] => json!({
                    "openapi":"3.1.0", "paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}},
                }),
                ["GET", "/api/experimental/job?sessionID=ses_fixture"] => json!({"data":[]}),
                ["GET", "/api/session/ses_fixture/message?order=desc"] => json!({"data":[
                    {"id":ANSWER,"type":"assistant","parentID":TURN,"finish":"stop",
                     "time":{"created":2,"completed":3},"content":[{"type":"text","text":"The answer"}]},
                    {"id":TURN,"type":"user","text":"fixture","time":{"created":1}},
                ]}),
                other => panic!("unexpected native request: {other:?}"),
            }.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",
                reply.len()
            );
            socket
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
    });
    let mut launch = config(
        root.path(),
        "opencode",
        env!("CARGO_BIN_EXE_herder_ahap_opencode"),
    );
    launch.env = vec![
        ("OPENCODE_URL".into(), format!("http://{address}")),
        ("AHAP_HOST_ID".into(), "local".into()),
        ("AHAP_INSTANCE_ID".into(), "fixture".into()),
    ];
    tokio::task::spawn_blocking(move || assert_turn_contract(launch))
        .await
        .unwrap();
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}
