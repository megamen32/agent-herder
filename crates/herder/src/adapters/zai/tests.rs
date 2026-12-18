//! Unit tests for Z.ai normalization, projection and account-scope checks.
use super::*;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};

const OBSERVED_SHAPE: &str =
    include_str!("../../../../../acceptance/native/z-ai/messages-batch.json");
const CHAT_LIST_SHAPE: &str = include_str!("../../../../../acceptance/native/z-ai/chat-list.json");
const RECENT_TWO_CHATS: &str =
    include_str!("../../../../../acceptance/native/z-ai/recent-two-chats.json");

async fn fake_cdp(listed_scope: Option<String>) -> (String, tokio::task::JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let endpoint = format!("ws://{address}/devtools/page/target-1");
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        let attached_scope = "a".repeat(64);
        let mut account_checked = false;
        let mut commands_after_account_check = 0;
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            if account_checked {
                commands_after_account_check += 1;
            }
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request.get("id").and_then(Value::as_u64).unwrap();
            let method = request.get("method").and_then(Value::as_str).unwrap();
            let result = match method {
                "Target.getTargetInfo" => serde_json::json!({"targetInfo":{
                    "targetId":"target-1","browserContextId":"context-1"
                }}),
                "Runtime.evaluate" => {
                    let expression = request
                        .pointer("/params/expression")
                        .and_then(Value::as_str)
                        .unwrap();
                    let value = if expression.contains(r#""op":"account""#) {
                        assert!(!account_checked, "list performs its own account proof");
                        account_checked = true;
                        serde_json::json!({"origin":"https://chat.z.ai", "scope": attached_scope, "scope_verified":true})
                    } else if expression.contains("scope_verified:true") {
                        match listed_scope.as_deref() {
                            Some(scope) => {
                                let prefix = if scope == attached_scope { "a" } else { "b" };
                                serde_json::json!({
                                    "origin":"https://chat.z.ai",
                                    "scope":scope,
                                    "scope_verified":true,
                                    "chats":[{"id":format!("{prefix}001000000000001")}]
                                })
                            }
                            None => serde_json::json!({
                                "origin":"https://chat.z.ai",
                                "error":"account_unverified"
                            }),
                        }
                    } else {
                        panic!("unexpected page operation");
                    };
                    serde_json::json!({"result":{"value":value}})
                }
                _ => panic!("unexpected fake CDP method: {method}"),
            };
            let response = serde_json::json!({"id":id,"result":result});
            socket
                .send(Message::Text(response.to_string().into()))
                .await
                .unwrap();
        }
        commands_after_account_check
    });
    (endpoint, task)
}

fn fake_identity() -> CdpTargetIdentity {
    CdpTargetIdentity {
        node_id: "node-1".into(),
        instance_id: "instance-1".into(),
        browser_context_id: "context-1".into(),
        target_id: "target-1".into(),
    }
}

#[tokio::test]
async fn blank_attachment_captions_are_refused_without_a_cdp_command() {
    use crate::adapters::browser::{BrowserAttachment, BrowserSubmitError};

    let (endpoint, server) = fake_cdp(None).await;
    let mut reader = ZaiReader::attach(&endpoint, fake_identity(), &"a".repeat(64))
        .await
        .unwrap();
    let files = [BrowserAttachment {
        name: "note.txt".into(),
        mime_type: "text/plain".into(),
        data_base64: "QQ==".into(),
    }];
    for caption in ["", " \t\r\n", "\u{a0}\u{feff}\u{2029}"] {
        assert_eq!(
            reader
                .submit_with_attachments(Some("aaaa000000000001"), caption, &files)
                .await,
            Err(BrowserSubmitError::BeforeSend),
        );
    }
    reader.close().await;
    assert_eq!(server.await.unwrap(), 0);
}

#[test]
fn validates_chat_and_preserves_requested_order_and_text_blocks() {
    let messages = normalize_batch(
        "chat-fixture-z-001",
        &["user-001", "assistant-001"],
        OBSERVED_SHAPE,
    )
    .unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, Role::User);
    assert_eq!(messages[0].text, "question text");
    assert_eq!(messages[1].role, Role::Assistant);
    assert_eq!(messages[1].text, "answer\ncontinued");
    assert_eq!(messages[1].timestamp, Some(1_794_052_801));
    assert_eq!(messages[1].model.as_deref(), Some("fixture-model"));
}

#[test]
fn rejects_a_batch_for_another_chat() {
    assert_eq!(
        normalize_batch("different-chat", &["user-001"], OBSERVED_SHAPE),
        Err(NormalizeError::ChatMismatch)
    );
}

#[test]
fn projects_stable_chat_ids_from_native_list() {
    let list: Value = serde_json::from_str(CHAT_LIST_SHAPE).unwrap();
    let chats = normalize_chat_list(&list).unwrap();
    assert_eq!(
        chats
            .iter()
            .map(|chat| chat.id.as_str())
            .collect::<Vec<_>>(),
        ["c001000000000001", "c002000000000002"]
    );
}

#[test]
fn rejects_malformed_or_duplicate_chat_ids() {
    assert_eq!(
        normalize_chat_list(&serde_json::json!([
            {"id":"c001000000000001"},
            {"id":"c001000000000001"}
        ])),
        Err(NormalizeError::InvalidPayload)
    );
    assert_eq!(
        normalize_chat_list(&serde_json::json!([{"id":"not/a/native-id"}])),
        Err(NormalizeError::InvalidPayload)
    );
}

#[test]
fn recent_projection_keeps_message_ids_and_leaves_unobserved_refs_unknown() {
    let messages = normalize_batch(
        "chat-fixture-z-001",
        &["user-001", "assistant-001"],
        OBSERVED_SHAPE,
    )
    .unwrap();
    let recent = project_recent_messages(&messages);
    let user = recent.user.unwrap();
    let assistant = recent.assistant.unwrap();
    assert_eq!(user.message_id.as_deref(), Some("user-001"));
    assert_eq!(assistant.message_id.as_deref(), Some("assistant-001"));
    assert_eq!(user.turn_id, None);
    assert_eq!(assistant.turn_id, None);
    assert_eq!(assistant.reply_to_input_id, None);
    assert_eq!(recent.assistant_replies_to_user, None);
    assert_eq!(assistant.partial, None);
}

#[test]
fn two_native_chats_keep_role_slots_and_message_ids_isolated() {
    let chats: Value = serde_json::from_str(RECENT_TWO_CHATS).unwrap();
    let chats = chats.as_array().unwrap();
    assert_eq!(chats.len(), 2);
    for chat in chats {
        let chat_id = chat.get("chat_id").and_then(Value::as_str).unwrap();
        let data = chat.get("data").unwrap();
        let requested: Vec<&str> = data
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let batch = serde_json::to_string(&serde_json::json!({
            "chat_id": chat_id,
            "data": data
        }))
        .unwrap();
        let messages = normalize_batch(chat_id, &requested, &batch).unwrap();
        let recent = project_recent_messages(&messages);
        let user = recent.user.unwrap();
        let assistant = recent.assistant.unwrap();
        assert!(user.message_id.as_deref().unwrap().starts_with(chat_id));
        assert!(
            assistant
                .message_id
                .as_deref()
                .unwrap()
                .starts_with(chat_id)
        );
        assert_eq!(user.turn_id, None);
        assert_eq!(assistant.turn_id, None);
        assert_eq!(assistant.reply_to_input_id, None);
        assert_eq!(user.partial, None);
        assert_eq!(assistant.partial, None);
        assert_eq!(assistant.truncated, None);
        assert_eq!(recent.assistant_replies_to_user, None);
    }
}

#[tokio::test]
async fn list_chats_rejects_account_changed_between_preflight_and_list_result() {
    let (endpoint, server) = fake_cdp(Some("b".repeat(64))).await;
    let mut reader = ZaiReader::attach(&endpoint, fake_identity(), &"a".repeat(64))
        .await
        .unwrap();
    let result = reader.list_chats().await;
    reader.close().await;
    server.await.unwrap();
    assert_eq!(result, Err(ZaiReadError::AccountMismatch));
}

#[tokio::test]
async fn list_chats_allows_the_same_verified_account() {
    let (endpoint, server) = fake_cdp(Some("a".repeat(64))).await;
    let mut reader = ZaiReader::attach(&endpoint, fake_identity(), &"a".repeat(64))
        .await
        .unwrap();
    let result = reader.list_chats().await;
    reader.close().await;
    server.await.unwrap();
    assert_eq!(result.unwrap()[0].id, "a001000000000001");
}

#[tokio::test]
async fn list_chats_fails_closed_when_account_identity_is_unavailable() {
    let (endpoint, server) = fake_cdp(None).await;
    let mut reader = ZaiReader::attach(&endpoint, fake_identity(), &"a".repeat(64))
        .await
        .unwrap();
    let result = reader.list_chats().await;
    reader.close().await;
    server.await.unwrap();
    assert_eq!(result, Err(ZaiReadError::AccountMismatch));
}

#[test]
fn transcript_projection_preserves_native_block_types_indices_and_known_limits() {
    let identity = fake_identity();
    let batch: Batch = serde_json::from_str(OBSERVED_SHAPE).unwrap();
    let ids = vec!["user-001".to_owned(), "assistant-001".to_owned()];
    let account_scope = "account-scope-a".repeat(4);
    let page = project_transcript_page(
        "principal-test",
        &account_scope,
        &identity,
        "chat-fixture-z-001",
        &ids,
        &batch,
    )
    .unwrap();

    assert_eq!(page.blocks.len(), 4);
    assert_eq!(
        page.blocks[0].source.session.native_session_id,
        "chat-fixture-z-001"
    );
    assert_eq!(page.blocks[0].source.session.instance.node.0, "node-1");
    assert_eq!(
        page.blocks[0].source.session.instance.instance_id,
        "instance-1"
    );
    assert_eq!(page.blocks[0].source.message_id, "user-001");
    assert_eq!(page.blocks[0].kind, TranscriptBlockKind::Text);
    assert_eq!(page.blocks[0].native_type, None);
    assert_eq!(page.blocks[0].source_field.as_deref(), Some("content"));
    assert_eq!(page.blocks[0].block_index, None);
    assert_eq!(page.blocks[0].text.as_deref(), Some(" question text "));
    assert_eq!(page.blocks[1].source.message_id, "assistant-001");
    assert_eq!(page.blocks[1].native_type.as_deref(), Some("markdown"));
    assert_eq!(page.blocks[1].source_field, None);
    assert_eq!(page.blocks[1].block_index, Some(0));
    assert_eq!(page.blocks[1].text.as_deref(), Some("answer"));
    assert_eq!(page.blocks[2].source.message_id, "assistant-001");
    assert_eq!(page.blocks[2].native_type.as_deref(), Some("image"));
    assert_eq!(page.blocks[2].block_index, Some(1));
    assert_eq!(page.blocks[2].text, None);
    assert_eq!(page.blocks[3].source.message_id, "assistant-001");
    assert_eq!(page.blocks[3].native_type.as_deref(), Some("text"));
    assert_eq!(page.blocks[3].block_index, Some(2));
    assert_eq!(page.blocks[3].text.as_deref(), Some("continued"));
    assert_eq!(page.next_cursor, None);
    assert!(page.truncated);
    assert!(page.is_complete());
}

#[test]
fn transcript_snapshot_binds_full_session_account_and_principal() {
    let identity = fake_identity();
    let batch: Batch = serde_json::from_str(OBSERVED_SHAPE).unwrap();
    let ids = vec!["user-001".to_owned(), "assistant-001".to_owned()];
    let account_scope = "account-scope-a".repeat(4);
    let page = project_transcript_page(
        "principal-test",
        &account_scope,
        &identity,
        "chat-fixture-z-001",
        &ids,
        &batch,
    )
    .unwrap();
    let other_node = CdpTargetIdentity {
        node_id: "node-2".into(),
        ..identity.clone()
    };
    let other_instance = CdpTargetIdentity {
        instance_id: "instance-2".into(),
        ..identity.clone()
    };
    let other_account = "account-scope-b".repeat(4);
    let other_principal = "principal-other";
    let snapshot_for = |principal: &str, account: &str, target: &CdpTargetIdentity| {
        project_transcript_page(
            principal,
            account,
            target,
            "chat-fixture-z-001",
            &ids,
            &batch,
        )
        .unwrap()
        .snapshot_id
    };
    assert_ne!(
        page.snapshot_id,
        snapshot_for("principal-test", &account_scope, &other_node)
    );
    assert_ne!(
        page.snapshot_id,
        snapshot_for("principal-test", &account_scope, &other_instance)
    );
    assert_ne!(
        page.snapshot_id,
        snapshot_for("principal-test", &other_account, &identity)
    );
    assert_ne!(
        page.snapshot_id,
        snapshot_for(other_principal, &account_scope, &identity)
    );
}

#[test]
fn snapshot_fields_are_length_delimited_even_when_values_contain_nul() {
    let mut left = Sha256::new();
    update_snapshot_field(&mut left, b"a\0b");
    update_snapshot_field(&mut left, b"c");
    let mut right = Sha256::new();
    update_snapshot_field(&mut right, b"a");
    update_snapshot_field(&mut right, b"b\0c");
    assert_ne!(left.finalize(), right.finalize());
}
