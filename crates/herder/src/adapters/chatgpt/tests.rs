use super::*;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{accept_async, tungstenite::Message};

const OBSERVED_SHAPE: &str =
    include_str!("../../../../../acceptance/native/chatgpt/conversation.json");

async fn fake_browser(
    listed_context: &str,
    verified_context: &str,
    inject_unmatched_replies: bool,
    disconnect_on_conversation: bool,
) -> (String, tokio::task::JoinHandle<Vec<Value>>) {
    let listener = crate::test_ports::loopback_listener_async();
    let address = listener.local_addr().unwrap();
    let endpoint = format!("ws://{address}/devtools/browser/chatgpt-fixture");
    let listed_context = listed_context.to_owned();
    let verified_context = verified_context.to_owned();
    let fixture = normalize_conversation("chat-fixture-001", OBSERVED_SHAPE).unwrap();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        let mut requests = Vec::new();
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request.get("id").and_then(Value::as_u64).unwrap();
            let method = request.get("method").and_then(Value::as_str).unwrap();
            requests.push(request.clone());
            let result = match method {
                "Browser.getVersion" => serde_json::json!({"product":"Chrome/fixture"}),
                "Target.getTargets" => serde_json::json!({"targetInfos":[
                    {"targetId":"neighbor-target","browserContextId":"neighbor-context","type":"page","url":"https://chatgpt.com/c/neighbor"},
                    {"targetId":"chatgpt-target","browserContextId":listed_context,"type":"page","url":"https://chatgpt.com/c/chat-fixture-001"}
                ]}),
                "Target.attachToTarget" => {
                    assert_eq!(
                        request.pointer("/params/targetId").and_then(Value::as_str),
                        Some("chatgpt-target")
                    );
                    assert_eq!(
                        request.pointer("/params/flatten").and_then(Value::as_bool),
                        Some(true)
                    );
                    serde_json::json!({"sessionId":"chatgpt-session"})
                }
                "Target.getTargetInfo" => serde_json::json!({"targetInfo":{
                    "targetId":"chatgpt-target","browserContextId":verified_context
                }}),
                "Runtime.evaluate" => {
                    let expression = request
                        .pointer("/params/expression")
                        .and_then(Value::as_str)
                        .unwrap();
                    if expression.starts_with("/* herder.chatgpt.read */") {
                        if disconnect_on_conversation {
                            socket.close(None).await.unwrap();
                            break;
                        }
                        serde_json::json!({"result":{"value":{
                            "origin":"https://chatgpt.com","scope":"a".repeat(64),
                            "value":{"id":"chat-fixture-001","messages":fixture}
                        }}})
                    } else {
                        assert!(expression.contains("/api/auth/session"));
                        serde_json::json!({"result":{"value":{
                            "origin":"https://chatgpt.com","scope":"a".repeat(64)
                        }}})
                    }
                }
                other => panic!("unexpected CDP method in read-only fixture: {other}"),
            };
            if inject_unmatched_replies {
                socket
                    .send(Message::Text(
                        serde_json::json!({
                            "method":"Target.targetCreated","params":{}
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();
                socket
                    .send(Message::Text(
                        serde_json::json!({
                            "id":id + 1000,"result":{}
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();
            }
            socket
                .send(Message::Text(
                    serde_json::json!({"id":id,"result":result})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
        }
        requests
    });
    (endpoint, task)
}

async fn fake_page_that_stalls() -> (String, tokio::task::JoinHandle<Vec<Value>>) {
    let listener = crate::test_ports::loopback_listener_async();
    let address = listener.local_addr().unwrap();
    let endpoint = format!("ws://{address}/devtools/page/chatgpt-target");
    let task =
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            let mut requests = Vec::new();
            while let Some(Ok(Message::Text(text))) = socket.next().await {
                let request: Value = serde_json::from_str(&text).unwrap();
                let id = request.get("id").and_then(Value::as_u64).unwrap();
                let method = request
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap()
                    .to_owned();
                requests.push(request);
                if method == "Target.getTargetInfo" {
                    socket.send(Message::Text(serde_json::json!({
                    "id":id,"result":{"targetInfo":{
                        "targetId":"chatgpt-target","browserContextId":"chatgpt-context"
                    }}
                }).to_string().into())).await.unwrap();
                } else if method != "Runtime.evaluate" {
                    panic!("unexpected page CDP method: {method}");
                }
                // Deliberately leave Runtime.evaluate unanswered; the client
                // must time out once and must not retry the read.
            }
            requests
        });
    (endpoint, task)
}

fn fake_identity() -> CdpTargetIdentity {
    CdpTargetIdentity {
        node_id: "node-fixture".into(),
        instance_id: "instance-fixture".into(),
        browser_context_id: "chatgpt-context".into(),
        target_id: "chatgpt-target".into(),
    }
}

#[test]
fn follows_current_branch_and_filters_internal_assistant_messages() {
    let messages = normalize_conversation("chat-fixture-001", OBSERVED_SHAPE).unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, Role::User);
    assert_eq!(messages[0].text, "hello\nfrom object part");
    assert_eq!(messages[1].role, Role::Assistant);
    assert_eq!(messages[1].text, "fixture answer");
    assert_eq!(messages[1].model.as_deref(), Some("fixture-model"));
}

#[test]
fn projects_files_and_pointer_only_images_without_following_text_links() {
    let data = serde_json::json!({"conversation_id":"chat", "messages":[
        {"id":"u", "author":{"role":"user"}, "metadata":{"attachments":[
            {"id":"file-bin", "name":"data.bin", "mimeType":"application/octet-stream"},
            {"id":"../host", "name":"bad", "mimeType":"text/plain"}]}},
        {"id":"a", "author":{"role":"assistant"},
         "metadata":{"attachments":[{"id":"file-image", "name":"render.webp", "mimeType":"image/webp"}]},
         "content":{"parts":[
            {"content_type":"image_asset_pointer", "asset_pointer":"file-service://file-image",
             "metadata":{"filename":"render.webp", "mime_type":"image/webp"}},
            {"content_type":"image_asset_pointer", "asset_pointer":"sediment://file-unknown"},
            "[report](sandbox:/mnt/data/report.pdf)"]}},
        {"id":"hidden", "author":{"role":"assistant"}, "channel":"analysis",
         "metadata":{"attachments":[{"id":"private"}]}}
    ]});
    let rows = normalize_conversation("chat", &data.to_string()).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].text.is_empty());
    assert_eq!(rows[0].attachments.len(), 1);
    assert_eq!(rows[0].attachments[0].id, "file-bin");
    assert!(!rows[0].attachments[0].image);
    let files = &rows[1].attachments;
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].name, "render.webp");
    assert_eq!(files[0].mime_type, "image/webp");
    assert!(files[0].image);
    assert_eq!(files[1].name, "file-unknown");
    assert_eq!(files[1].mime_type, "application/octet-stream");
    assert!(files[1].image);
}

#[test]
fn rejects_a_fork_without_a_selected_tip() {
    let input = r#"{"conversation_id":"chat","mapping":{
        "root":{},"left":{"parent":"root"},"right":{"parent":"root"}
    }}"#;
    assert_eq!(
        normalize_conversation("chat", input),
        Err(NormalizeError::MissingMapping)
    );
}

#[test]
fn rejects_a_payload_for_another_conversation() {
    assert_eq!(
        normalize_conversation("different-chat", OBSERVED_SHAPE),
        Err(NormalizeError::ConversationMismatch)
    );
}

#[tokio::test]
async fn attaches_to_exact_context_and_reads_without_create_or_send() {
    let (endpoint, server) =
        fake_browser("chatgpt-context", "chatgpt-context", true, false).await;
    let mut reader =
        ChatGptReader::attach_via_browser(&endpoint, fake_identity(), &"a".repeat(64), None)
            .await
            .unwrap();
    assert_eq!(reader.identity(), &fake_identity());
    assert_eq!(reader.account_scope(), "a".repeat(64));

    let messages = reader.read_conversation("chat-fixture-001").await.unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, Role::User);
    assert_eq!(messages[0].text, "hello\nfrom object part");
    assert_eq!(messages[1].role, Role::Assistant);
    assert_eq!(messages[1].text, "fixture answer");
    reader.close().await;

    let requests = server.await.unwrap();
    let methods = requests
        .iter()
        .filter_map(|request| request.get("method").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert!(methods.contains(&"Target.attachToTarget"));
    assert_eq!(
        methods
            .iter()
            .filter(|method| **method == "Runtime.evaluate")
            .count(),
        2
    );
    assert!(!methods.iter().any(|method| {
        method.starts_with("DOM.")
            || method.starts_with("Input.")
            || matches!(*method, "Target.createTarget" | "Target.closeTarget")
    }));
    assert!(
        requests
            .iter()
            .filter(|request| request.get("method").and_then(Value::as_str)
                == Some("Runtime.evaluate"))
            .all(|request| request.get("sessionId").and_then(Value::as_str)
                == Some("chatgpt-session"))
    );
}

#[tokio::test]
async fn rejects_chatgpt_target_from_another_browser_context_before_page_read() {
    let (endpoint, server) =
        fake_browser("neighbor-context", "neighbor-context", false, false).await;
    let result =
        ChatGptReader::attach_via_browser(&endpoint, fake_identity(), &"a".repeat(64), None)
            .await;
    assert!(matches!(
        result,
        Err(ChatGptReadError::Cdp(CdpError::InvalidIdentity))
    ));
    let requests = server.await.unwrap();
    let methods = requests
        .iter()
        .filter_map(|request| request.get("method").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert!(!methods.contains(&"Target.attachToTarget"));
    assert!(!methods.contains(&"Runtime.evaluate"));
    assert!(!methods.contains(&"Target.createTarget"));
}

#[tokio::test]
async fn read_disconnect_returns_unknown_without_replaying_conversation_fetch() {
    let (endpoint, server) =
        fake_browser("chatgpt-context", "chatgpt-context", false, true).await;
    let mut reader =
        ChatGptReader::attach_via_browser(&endpoint, fake_identity(), &"a".repeat(64), None)
            .await
            .unwrap();
    let result = reader.read_conversation("chat-fixture-001").await;
    reader.close().await;

    assert!(matches!(
        result,
        Err(ChatGptReadError::Cdp(CdpError::OutcomeUnknown { .. }))
    ));
    let requests = server.await.unwrap();
    let reads = requests
        .iter()
        .filter(|request| {
            request.get("method").and_then(Value::as_str) == Some("Runtime.evaluate")
                && request
                    .pointer("/params/expression")
                    .and_then(Value::as_str)
                    .is_some_and(|expression| {
                        expression.starts_with("/* herder.chatgpt.read */")
                    })
        })
        .count();
    assert_eq!(reads, 1);
    assert!(!requests.iter().any(|request| {
        request.get("method").and_then(Value::as_str) == Some("Target.createTarget")
    }));
}

#[tokio::test]
async fn stalled_first_send_witness_stops_within_remaining_rpc_budget() {
    let (endpoint, server) = fake_page_that_stalls().await;
    let connection = CdpConnection::connect_page_with_timeout(
        &endpoint,
        fake_identity(),
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    let mut reader = ChatGptReader::from_connection(
        PageConnection::Direct(connection),
        &"a".repeat(64),
        true,
    );
    let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
    let route = tokio::time::timeout(
        Duration::from_secs(1),
        reader.first_send_route("ticket", deadline),
    )
    .await
    .expect("witness exceeded the remaining budget")
    .unwrap();
    assert_eq!(route, None);
    drop(reader);
    assert!(
        server
            .await
            .unwrap()
            .iter()
            .any(|request| request["method"] == "Runtime.evaluate")
    );
}

#[tokio::test]
async fn cdp_timeout_is_bound_to_one_request_id_and_is_not_retried() {
    let (endpoint, server) = fake_page_that_stalls().await;
    let mut connection = CdpConnection::connect_page_with_timeout(
        &endpoint,
        fake_identity(),
        Duration::from_millis(30),
    )
    .await
    .unwrap();
    let result = connection.evaluate("fake read that never returns").await;
    connection.close().await;

    let request_id = match result {
        Err(CdpError::OutcomeUnknown { request_id }) => request_id,
        other => panic!("expected request timeout, got {other:?}"),
    };
    let requests = server.await.unwrap();
    let reads = requests
        .iter()
        .filter(|request| {
            request.get("method").and_then(Value::as_str) == Some("Runtime.evaluate")
        })
        .collect::<Vec<_>>();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].get("id").and_then(Value::as_u64), Some(request_id));
}
