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

/// One good first inventory page; the second page (the request carrying a
/// cursor) is answered by the test's `answer`.
const FIRST_PAGE_BODY: &str = r#"{"data":[{"id":"ses_inventory_first","title":"first page","projectID":"proj","time":{"created":1.0,"updated":1.0},"location":{"directory":"/tmp"}}],"cursor":{"previous":null,"next":"cursor-2"}}"#;

async fn serve_inventory(stream: TcpStream, answer: fn(&str) -> (u16, String)) {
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
    let (status, body) = if path == "/openapi.json" {
        (
            200,
            r#"{"openapi":"3.1.0","paths":{"/api/session":{"get":{}}}}"#.to_owned(),
        )
    } else {
        answer(&path)
    };
    let reason = match status {
        200 => "200 OK",
        401 => "401 Unauthorized",
        _ => "503 Service Unavailable",
    };
    let response = format!(
        "HTTP/1.1 {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .into_inner()
        .write_all(response.as_bytes())
        .await
        .unwrap();
}

async fn inventory_reader(endpoint: String) -> (OpenCodeSessionReader, tempfile::TempDir) {
    let directory = tempfile::TempDir::new().unwrap();
    let connection = OpenCodeConnection::open_read_only(
        InstanceRef {
            node: NodeRef("loopback".into()),
            instance_id: "opencode-inventory-test".into(),
        },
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
    (OpenCodeSessionReader::new(connection), directory)
}

fn transient_second_page(path: &str) -> (u16, String) {
    if path.contains("cursor=") {
        (503, String::new())
    } else if path.starts_with("/api/session") {
        (200, FIRST_PAGE_BODY.to_owned())
    } else {
        (200, "{}".to_owned())
    }
}

fn unauthorized_second_page(path: &str) -> (u16, String) {
    if path.contains("cursor=") {
        (401, String::new())
    } else {
        transient_second_page(path)
    }
}

fn transient_first_page(path: &str) -> (u16, String) {
    if path.starts_with("/api/session") {
        (503, String::new())
    } else {
        (200, "{}".to_owned())
    }
}

async fn served_inventory(
    answer: fn(&str) -> (u16, String),
) -> (OpenCodeSessionReader, tokio::task::JoinHandle<()>, tempfile::TempDir) {
    let listener = crate::test_ports::loopback_listener_async();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            serve_inventory(stream, answer).await;
        }
    });
    let (reader, directory) = inventory_reader(endpoint).await;
    (reader, server, directory)
}

fn wanted_inventory_ids() -> BTreeSet<String> {
    BTreeSet::from(["ses_inventory_first".into(), "ses_inventory_older".into()])
}

#[tokio::test]
async fn a_transient_second_page_keeps_the_verified_first_page_as_incomplete() {
    let (reader, server, _directory) = served_inventory(transient_second_page).await;
    let inventory = reader.search_inventory(&wanted_inventory_ids()).await.unwrap();
    server.abort();
    assert_eq!(inventory.sessions.len(), 1, "{inventory:?}");
    assert_eq!(
        inventory.sessions[0].address.native_session_id,
        "ses_inventory_first"
    );
    assert!(
        !inventory.complete,
        "a failed later page is not a complete inventory"
    );
}

#[tokio::test]
async fn an_identity_failure_on_a_later_page_still_fails_the_inventory() {
    let (reader, server, _directory) = served_inventory(unauthorized_second_page).await;
    let inventory = reader.search_inventory(&wanted_inventory_ids()).await;
    server.abort();
    let error = inventory.unwrap_err();
    assert!(error.0.contains("identity"), "{error:?}");
}

#[tokio::test]
async fn a_transient_first_page_still_fails_the_inventory() {
    let (reader, server, _directory) = served_inventory(transient_first_page).await;
    let inventory = reader.search_inventory(&wanted_inventory_ids()).await;
    server.abort();
    let error = inventory.unwrap_err();
    assert!(error.0.contains("503"), "{error:?}");
}
