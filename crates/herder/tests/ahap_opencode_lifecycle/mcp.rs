//! End-to-end stdio with the shipped OpenCode adapter binary, not the bridge.
use herder::adapters::ahap::{AhapClient, AhapConfig};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const ADAPTER: &str = env!("CARGO_BIN_EXE_herder_ahap_opencode");

struct PlainMcp {
    child: Child,
    input: ChildStdin,
    output: mpsc::Receiver<Value>,
    id: u64,
}

impl PlainMcp {
    fn open(config: &AhapConfig) -> Self {
        let mut child = Command::new(ADAPTER)
            .current_dir(&config.cwd)
            .env_clear()
            .envs(config.env.clone())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, output) = mpsc::sync_channel(4);
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let frame = serde_json::from_str(&line.unwrap()).unwrap();
                if tx.send(frame).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            output,
            id: 0,
        }
    }

    fn call(&mut self, method: &str, mut params: Value) -> Value {
        // Independent, ordinary MCP client: no AHAP codec or client library.
        self.id += 1;
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":{}});
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})
        )
        .unwrap();
        let answer = self.output.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(answer["id"], self.id);
        assert!(answer.get("error").is_none(), "{answer}");
        let result = &answer["result"];
        assert_eq!(result["resultType"], "complete");
        assert_ne!(result["isError"], true, "{answer}");
        result.clone()
    }
}

impl Drop for PlainMcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn config(cwd: &Path, url: &str) -> AhapConfig {
    AhapConfig {
        instance_id: "mcp-opencode-proof".into(),
        harness: "opencode".into(),
        executable: ADAPTER.into(),
        args: vec![],
        cwd: cwd.into(),
        env: [
            ("AHAP_WIRE", "mcp"),
            ("OPENCODE_URL", url),
            ("AHAP_HOST_ID", "local"),
            ("AHAP_INSTANCE_ID", "mcp-opencode-proof"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect(),
        timeout: Duration::from_secs(20),
    }
}

fn ordinary_client(config: &AhapConfig) {
    let mut client = PlainMcp::open(config);
    assert!(client.call("server/discover", json!({}))["capabilities"]["tools"].is_object());
    let tools = client.call("tools/list", json!({}));
    for name in [
        "ahap_init",
        "ahap_send_message",
        "ahap_stop_session",
        "ahap_poll_events",
    ] {
        assert!(
            tools["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == name),
            "{name}"
        );
    }
    assert_eq!(
        client
            .call("tools/call", json!({"name":"ahap_init","arguments":{}}))
            .get("structuredContent"),
        Some(&Value::Null)
    );
}

fn prompt(client: &AhapClient, id: &str, key: &str, text: &str) {
    let receipt = client
        .call(
            "sendMessage",
            json!({"id":id,"options":{"message":text,"inputId":key,"queue":true}}),
        )
        .unwrap();
    assert_eq!(receipt["ok"], true, "{receipt}");
    assert_eq!(receipt["inputId"], key, "{receipt}");
    println!("send {key}: {:?}", receipt["admission"]);
}

fn wait_for_event(client: &AhapClient, id: &str, kind: &str) {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let batch = client.call("pollEvents", json!({})).unwrap();
        assert_eq!(batch["dropped"], 0);
        if batch["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["sessionId"] == id && e["kind"] == kind)
        {
            println!("{id}: {kind}");
            return;
        }
        assert!(Instant::now() < deadline, "missing {kind} for {id}");
        thread::sleep(Duration::from_millis(75));
    }
}

fn stop(client: &AhapClient, id: &str) {
    let receipt = client
        .call("stopSession", json!({"id":id,"inputId":"stop-proof"}))
        .unwrap();
    assert_eq!(receipt["nativeInterrupt"], "acknowledged", "{receipt}");
    println!("{id}: stop acknowledged");
    wait_for_event(client, id, "turn.failed");
}

fn header(stream: &TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let mut size = 0;
    for line in reader.by_ref().lines() {
        let line = line.unwrap().to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(n) = line.strip_prefix("content-length: ") {
            size = n.parse().unwrap();
        }
    }
    let mut body = vec![0; size];
    reader.read_exact(&mut body).unwrap();
    first
}

fn reply(mut stream: TcpStream, body: &str) {
    write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
}

fn fixture(listener: TcpListener) -> usize {
    let mut sse = None;
    let mut prompts = 0;
    for incoming in listener.incoming() {
        let mut incoming = incoming.unwrap();
        let request = header(&incoming);
        let path = request.split_whitespace().nth(1).unwrap();
        let event = match path {
            "/openapi.json" | "/doc" => {
                reply(
                    incoming,
                    r#"{"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}}"#,
                );
                continue;
            }
            "/api/event" => {
                write!(incoming, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n: connected\n\n").unwrap();
                sse = Some(incoming);
                continue;
            }
            "/api/session/ses_mcp/prompt" => {
                prompts += 1;
                reply(incoming, r#"{"sessionID":"ses_mcp","admitted":true}"#);
                if prompts == 1 {
                    "session.execution.succeeded"
                } else {
                    "session.execution.started"
                }
            }
            "/api/session/ses_mcp/interrupt?resume=false" => {
                reply(incoming, r#"{"interrupted":true}"#);
                "session.execution.interrupted"
            }
            _ => panic!("unexpected OpenCode request: {request}"),
        };
        writeln!(
            sse.as_mut().unwrap(),
            "data: {}\n",
            json!({"type":event,"sessionID":"ses_mcp"})
        )
        .unwrap();
        if event == "session.execution.interrupted" {
            break;
        }
    }
    prompts
}

#[test]
fn mcp_stdio_controls_opencode_adapter_and_reports_terminal_events() {
    let tmp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = config(
        tmp.path(),
        &format!("http://{}", listener.local_addr().unwrap()),
    );
    let server = thread::spawn(move || fixture(listener));
    ordinary_client(&config);
    let client = AhapClient::open(config).unwrap();
    client.call("subscribeEvents", json!({})).unwrap();
    prompt(&client, "ses_mcp", "finish-proof", "Reply MCP-OK");
    wait_for_event(&client, "ses_mcp", "turn.completed");
    prompt(
        &client,
        "ses_mcp",
        "stop-proof",
        "Keep writing until interrupted",
    );
    wait_for_event(&client, "ses_mcp", "turn.started");
    stop(&client, "ses_mcp");
    assert_eq!(server.join().unwrap(), 2);
}

#[test]
#[ignore = "requires a dedicated, already running OpenCode instance and test model"]
fn mcp_stdio_live_opencode() {
    let tmp = tempfile::tempdir().unwrap();
    // Never use a production URL, workspace, credentials, or model implicitly.
    let url = std::env::var("AHAP_MCP_LIVE_OPENCODE_URL").expect("isolated OpenCode loopback URL");
    let model = std::env::var("AHAP_MCP_LIVE_OPENCODE_MODEL").expect("test provider/model");
    let parsed = reqwest::Url::parse(&url).unwrap();
    assert_eq!(parsed.scheme(), "http");
    assert!(matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]")) && parsed.port().is_some());
    let mut config = config(tmp.path(), &url);
    // A real `opencode serve` always requires its password; the fixture has none.
    if let Ok(password) = std::env::var("AHAP_MCP_LIVE_OPENCODE_PASSWORD") {
        config
            .env
            .push(("OPENCODE_SERVER_PASSWORD".into(), password));
    }
    ordinary_client(&config);
    let client = AhapClient::open(config).unwrap();
    client.call("subscribeEvents", json!({})).unwrap();
    let row = client
        .call(
            "createSession",
            json!({"options":{
                "cwd":tmp.path(),"name":"isolated AHAP MCP acceptance","model":model
            }}),
        )
        .unwrap();
    let id = row["id"].as_str().unwrap();
    prompt(
        &client,
        id,
        "finish-proof",
        "Reply with only MCP-OK. Do not use tools.",
    );
    wait_for_event(&client, id, "turn.completed");
    prompt(
        &client,
        id,
        "stop-proof",
        "Write a long story (at least 3000 words). Do not use tools.",
    );
    wait_for_event(&client, id, "turn.started");
    stop(&client, id);
}
