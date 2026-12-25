//! OpenCode 1.18 as recorded on server-88: the API description lives at `/doc`
//! (`/openapi.json` is the web app) and a prompt is nested under `prompt`.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    thread,
};

const DOC: &str = r##"{"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}},
"/api/session/{sessionID}/prompt":{"post":{"requestBody":{"content":{"application/json":{"schema":{"type":"object",
"properties":{"id":{"type":"string"},"prompt":{"$ref":"#/components/schemas/PromptInput"},"delivery":{"type":"string"}},
"required":["prompt"],"additionalProperties":false}}}}}}}}"##;

#[test]
fn a_message_reaches_an_opencode_that_describes_itself_at_doc() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut len = 0;
            for h in reader.by_ref().lines() {
                let h = h.unwrap().to_lowercase();
                if h.is_empty() { break; }
                if let Some(n) = h.strip_prefix("content-length: ") { len = n.parse().unwrap(); }
            }
            let mut bytes = vec![0; len];
            reader.read_exact(&mut bytes).unwrap();
            let path = line.split_whitespace().nth(1).unwrap();
            let prompt = path == "/api/session/ses_test/prompt";
            let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
            let (status, kind, reply) = match path {
                "/openapi.json" => ("200 OK", "text/html", "<!doctype html>".to_owned()),
                "/doc" => ("200 OK", "application/json", DOC.to_owned()),
                _ if prompt && body["prompt"]["text"] == "m" => ("200 OK", "application/json",
                    json!({"data":{"admittedSeq":1,"id":"msg_2ab1","sessionID":"ses_test","prompt":body["prompt"],"delivery":body["delivery"]}}).to_string()),
                _ if prompt => ("400 Bad Request", "application/json",
                    r#"{"_tag":"InvalidRequestError","message":"Missing key"}"#.to_owned()),
                _ => ("404 Not Found", "application/json", "{}".to_owned()),
            };
            write!(socket, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
            if prompt { return body; }
        }
        Value::Null
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_ahap_opencode"))
        .env("OPENCODE_URL", url).env_remove("OPENCODE_SERVER_PASSWORD")
        .env("AHAP_HOST_ID", "local").env("AHAP_INSTANCE_ID", "fixture")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut call = |method: &str, params: Value| {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","method":method,"params":params,"id":method})).unwrap();
        serde_json::from_str::<Value>(&lines.next().expect("the adapter must start").unwrap()).unwrap()
    };
    call("initialize", json!({"ahapVersion":"0.1","harness":"opencode"}));
    call("init", json!({}));
    let sent = call("sendMessage", json!({"id":"ses_test","options":{"message":"m","queue":true,"inputId":"key"}}));
    assert_eq!(sent["result"]["admission"], "accepted", "{sent}");
    assert_eq!(sent["result"]["nativeInputMessageId"], "msg_2ab1");
    assert_eq!(sent["result"]["inputId"], "key");
    assert_eq!(server.join().unwrap(), json!({"prompt":{"text":"m"},"delivery":"queue"}));
    drop(input);
    child.wait().unwrap();
}
