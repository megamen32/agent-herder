use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    thread,
};

#[test]
fn one_timed_out_prompt_parks_the_session_without_replay() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut stalled = None;
        let mut calls = vec![];
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line.split_whitespace().nth(1).unwrap().to_owned();
            let mut len = 0;
            for h in reader.by_ref().lines() {
                let h = h.unwrap().to_lowercase();
                if h.is_empty() { break; }
                if let Some(n) = h.strip_prefix("content-length: ") { len = n.parse().unwrap(); }
            }
            let mut bytes = vec![0; len];
            reader.read_exact(&mut bytes).unwrap();
            let body = match path.as_str() {
                "/openapi.json" => r#"{"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}}"#,
                "/api/event" => "data: {\"type\":\"session.execution.started\",\"sessionID\":\"ses_test\"}\r\n\r\n",
                "/api/session/ses_test/prompt" => {
                    calls.push((line,bytes));
                    stalled = Some(socket);
                    continue;
                }
                _ => {
                    calls.push((line,bytes));
                    r#"{"interrupted":true}"#
                }
            };
            write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            if calls.len() == 3 { break; }
        }
        drop(stalled);
        calls
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_ahap_opencode"))
        .env("OPENCODE_URL",url).env_remove("OPENCODE_SERVER_PASSWORD")
        .env("AHAP_HOST_ID","local").env("AHAP_INSTANCE_ID","fixture").env("AHAP_EVENT_DELIVERY","push")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();
    let mut send = |method:&str, params:Value| {
        writeln!(input,"{}",json!({"jsonrpc":"2.0","method":method,"params":params,"id":method})).unwrap();
    };
    send("initialize",json!({"ahapVersion":"0.1","harness":"opencode"}));
    assert!(next()["result"]["capabilities"]["methods"].is_array());
    send("init",json!({}));
    assert_eq!(next().get("result"),Some(&Value::Null));
    send("subscribeEvents",json!({}));
    assert_eq!(next().get("result"),Some(&Value::Null));
    for kind in ["process.connected","turn.started","process.disconnected"] {
        assert_eq!(next()["params"]["kind"],kind);
    }
    let session = json!({"id":"ses_test"});
    send("stopSession",session);
    assert_eq!(next()["result"]["ok"],true);
    send("sendMessage",json!({"id":"ses_test","options":{"message":"m","steer":true,"inputId":"key"}}));
    let result = next();
    assert_eq!(result["result"]["admission"],"unknown");
    assert_eq!(result["result"]["nativeInterrupt"],"acknowledged");
    assert_eq!(result["result"]["inputId"],"key");
    drop(input);
    assert!(child.wait().unwrap().success());
    let calls = server.join().unwrap();
    assert!(calls[0].0.starts_with("POST /api/session/ses_test/interrupt?resume=false "));
    assert_eq!(calls[0],calls[2]);
    assert!(calls[1].0.starts_with("POST /api/session/ses_test/prompt "));
    assert_eq!(serde_json::from_slice::<Value>(&calls[1].1).unwrap()["delivery"],"steer");
}
