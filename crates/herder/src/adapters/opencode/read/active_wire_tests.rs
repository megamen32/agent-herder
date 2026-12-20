//! External boundary: the live OpenCode server (`opencode serve`, 20.12) wraps
//! `/api/session/active` in a `{"data":{...}}` envelope. Before the fix the
//! reader failed on it, so sessions started outside herder were never
//! registered and stayed invisible in the web UI.
use super::*;
use crate::{
    config::Profile,
    domain::address::{InstanceRef, NodeRef},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
};

/// Body captured from server-100 on 20.12 (ids are real native ids).
const LIVE_ACTIVE_BODY: &str = r#"{"data":{"ses_d6ce73312ffeUkArcgggs7fDiq":{"type":"running"},"ses_d6cd3c090ffezxMJZjqKZjNhxg":{"type":"running"},"ses_d8e7d77b3ffeRn7ZY2vsRBqo59":{"type":"running"}}}"#;

async fn serve(stream: TcpStream) {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    let path = line.split_whitespace().nth(1).unwrap_or_default().to_owned();
    loop {
        let mut header = String::new();
        stream.read_line(&mut header).await.unwrap();
        if header == "\r\n" || header.is_empty() {
            break;
        }
    }
    let body = match path.as_str() {
        "/openapi.json" => r#"{"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/session/active":{"get":{}},"/api/event":{"get":{}}}}"#.to_owned(),
        "/api/session/active" => LIVE_ACTIVE_BODY.to_owned(),
        _ => "{}".to_owned(),
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.into_inner().write_all(response.as_bytes()).await.unwrap();
}

#[tokio::test]
async fn live_enveloped_active_inventory_names_every_running_session() {
    let directory = tempfile::TempDir::new().unwrap();
    let listener = crate::test_ports::loopback_listener_async();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            serve(stream).await;
        }
    });
    let connection = OpenCodeConnection::open(
        InstanceRef { node: NodeRef("loopback".into()), instance_id: "opencode-active-test".into() },
        &Profile {
            endpoint: Some(endpoint),
            runtime_cwd: directory.path().to_path_buf(),
            worktree_root: directory.path().to_path_buf(),
            secret_ref: None,
        },
        None,
    )
    .await
    .unwrap();
    let active = OpenCodeSessionReader::new(connection).active_ids().await.unwrap();
    server.abort();
    assert_eq!(
        active,
        BTreeSet::from([
            "ses_d6ce73312ffeUkArcgggs7fDiq".to_owned(),
            "ses_d6cd3c090ffezxMJZjqKZjNhxg".to_owned(),
            "ses_d8e7d77b3ffeRn7ZY2vsRBqo59".to_owned(),
        ])
    );
}
