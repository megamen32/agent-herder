//! OpenCode 1.18.28 as recorded on 25.12.2026: a prompt whose model it cannot
//! run is admitted, and then nothing follows. The history ends with the prompt
//! and the session is not active; only the log of the server names the reason.
use super::super::connection::OpenCodeConnection;
use super::*;
use crate::{config::Profile, domain::address::NodeRef};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const SESSION: &str = "ses_d52852ff0ffeJE7v7PwbaTnPre";

fn prompt(created: f64) -> Value {
    json!({"id":"msg_2ad7ad038001GKz75PYwpTvgS4","time":{"created":created},"text":"say ready","type":"user"})
}

fn answer(created: f64) -> Value {
    json!({"id":"msg_2ad7addf7001auWH4BH5k7UWJt","type":"assistant","time":{"created":created,"completed":created + 9.0},
        "content":[{"type":"text","id":"text-0","text":"ready"}],"finish":"stop"})
}

/// Serves `histories` one read after another, the last one for good. As the real
/// server does, it names a next page even after the last message; that page is empty.
async fn serve(active: Value, histories: Vec<Vec<Value>>) -> (OpenCodeSessionReader, SessionAddress) {
    let listener = crate::test_ports::loopback_listener_async();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let histories = Arc::new(Mutex::new(histories));
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut line = String::new();
            let mut reader = BufReader::new(&mut socket);
            reader.read_line(&mut line).await.unwrap();
            while !reader.buffer().ends_with(b"\r\n\r\n") {
                if reader.read_u8().await.is_err() {
                    break;
                }
            }
            let path = line.split_whitespace().nth(1).unwrap();
            let body = match path {
                "/openapi.json" => json!({"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}}),
                "/api/session/active" => json!({"data": active}),
                _ if !path.contains("/message") => json!({"data":{"id":SESSION,"projectID":"global","title":"New session",
                    "time":{"created":1.0,"updated":1.0},"location":{"directory":"/"}}}),
                _ if path.contains("cursor=end") => json!({"data": [], "cursor": {"previous": null, "next": null}}),
                _ => {
                    let mut left = histories.lock().unwrap();
                    let rows = if left.len() > 1 { left.remove(0) } else { left[0].clone() };
                    json!({"data": rows, "cursor": {"previous": "start", "next": "end"}})
                }
            }
            .to_string();
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = socket.write_all((head + &body).as_bytes()).await;
        }
    });
    let instance = InstanceRef { node: NodeRef("server-88".into()), instance_id: "opencode-88".into() };
    let profile = Profile { runtime_cwd: "/".into(), worktree_root: "/".into(), endpoint: Some(endpoint), secret_ref: None };
    let connection = OpenCodeConnection::open_read_only(instance.clone(), &profile, None).await.unwrap();
    (OpenCodeSessionReader::new(connection), SessionAddress { instance, native_session_id: SESSION.into() })
}

fn rows(messages: &[OpenCodeMessage]) -> Vec<Value> {
    messages.iter().map(|message| serde_json::to_value(message).unwrap()).collect()
}

async fn read(active: Value, histories: Vec<Vec<Value>>, page: Option<&str>) -> Vec<Value> {
    let (reader, address) = serve(active, histories).await;
    let read = match page {
        Some(cursor) => reader.get_session_messages_page(&address, cursor).await,
        None => reader.get_session_messages(&address, "test").await,
    };
    rows(&read.unwrap().messages)
}

/// The whole history, oldest first: what `session_messages` shows on a real server.
async fn read_whole(active: Value, histories: Vec<Vec<Value>>) -> Vec<Value> {
    let (reader, address) = serve(active, histories).await;
    rows(&reader.snapshot_messages(&address).await.unwrap())
}

fn long_ago() -> f64 {
    now_ms() - 60_000.0
}

#[tokio::test]
async fn a_prompt_that_never_became_a_turn_ends_with_a_named_failure() {
    let sent = long_ago();
    let rows = read(json!({}), vec![vec![prompt(sent)]], None).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let failed = rows.iter().find(|row| row["role"] == "assistant").unwrap();
    assert_eq!(failed["terminal_failure"], json!({"cause":"no_answer","httpStatus":null}));
    assert_eq!((&failed["parent_id"], &failed["created"]), (&prompt(sent)["id"], &json!(sent + 1.0)));
}

#[tokio::test]
async fn a_turn_that_runs_or_has_just_ended_is_left_alone() {
    let sent = long_ago();
    let running = json!({SESSION: {"type":"running"}});
    assert_eq!(read(running, vec![vec![prompt(sent)]], None).await.len(), 1);
    let rows = read(json!({}), vec![vec![prompt(sent)], vec![answer(sent + 5.0), prompt(sent)]], None).await;
    assert_eq!((rows.len(), &rows[0]["text"]), (2, &json!("ready")), "the answer came between the two reads");
    assert_eq!(read(json!({}), vec![vec![prompt(now_ms())]], None).await.len(), 1, "OpenCode may still be starting it");
    assert_eq!(read(json!({}), vec![vec![prompt(sent)]], Some("older")).await.len(), 1, "an older page has no end to judge");
}

#[tokio::test]
async fn the_whole_history_ends_with_the_named_failure_too() {
    let sent = long_ago();
    let whole = read_whole(json!({}), vec![vec![prompt(sent)]]).await;
    assert_eq!(whole.len(), 2, "{whole:?}");
    assert_eq!((&whole[0]["role"], &whole[1]["terminal_failure"]), (&json!("user"), &json!({"cause":"no_answer","httpStatus":null})));

    let running = json!({SESSION: {"type":"running"}});
    assert_eq!(read_whole(running, vec![vec![prompt(sent)]]).await.len(), 1);
    let answered = read_whole(json!({}), vec![vec![prompt(sent)], vec![prompt(sent), answer(sent + 5.0)]]).await;
    assert_eq!((answered.len(), &answered[1]["text"]), (2, &json!("ready")), "the answer came between the two reads");
}
