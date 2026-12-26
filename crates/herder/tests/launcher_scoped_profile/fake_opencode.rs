//! A loopback OpenCode for one scenario: `answer` gives the replies the test is
//! about, `idle_session` everything an owner asks of an ordinary idle session.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

pub(super) const SESSION: &str = "ses_Interrupted";

pub(super) struct Request {
    pub(super) method: String,
    /// Path with its query, as sent.
    pub(super) target: String,
    pub(super) body: Value,
}

pub(super) type Reply = (u16, Value);

/// Serves until the test process ends; returns the port.
pub(super) fn start(answer: impl FnMut(&Request) -> Option<Reply> + Send + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let answer = Arc::new(Mutex::new(answer));
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let answer = answer.clone();
            thread::spawn(move || {
                let Some(request) = read(&stream) else { return };
                let reply = (answer.lock().unwrap())(&request);
                write(stream, reply.unwrap_or_else(|| idle_session(&request)));
            });
        }
    });
    port
}

/// Pure: the reply of a server whose sessions are all idle and empty.
fn idle_session(request: &Request) -> Reply {
    let path = request.target.split('?').next().unwrap_or_default();
    match path {
        "/openapi.json" => (200, json!({"openapi":"3.1.0","paths":{
            "/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}})),
        "/api/session" => (200, json!({"data":[],"cursor":{"next":null}})),
        "/api/session/active" => (200, json!({"data":{}})),
        _ => match path.strip_prefix("/api/session/").map(|rest| rest.split_once('/')) {
            Some(None) => (200, json!({"data": session(path.rsplit('/').next().unwrap_or_default())})),
            Some(Some((_, "form" | "permission" | "inbox" | "message"))) => (200, json!({"data":[]})),
            _ => (404, json!({})),
        },
    }
}

pub(super) fn session(id: &str) -> Value {
    json!({"id":id,"projectID":"project","location":{"directory":"/"},
        "model":{"providerID":"fixture","id":"main"},"time":{"created":1000,"updated":1010,"idle":1010}})
}

fn read(stream: &TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace().map(str::to_owned);
    let (method, target) = (parts.next()?, parts.next()?);
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let Some((name, value)) = header.split_once(':') else { break };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request { method, target, body: serde_json::from_slice(&body).unwrap_or_default() })
}

fn write(mut stream: TcpStream, (status, body): Reply) {
    // 204 has no body, as in OpenCode.
    let body = if status == 204 { String::new() } else { body.to_string() };
    let length = if status == 204 { String::new() } else { format!("content-length: {}\r\n", body.len()) };
    let _ = write!(stream, "HTTP/1.1 {status} Fixture\r\ncontent-type: application/json\r\n{length}connection: close\r\n\r\n{body}");
}
