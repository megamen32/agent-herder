//! Pure Z.ai normalization: batch and chat-list projection from raw native JSON.
use super::*;

#[derive(Debug, Deserialize)]
pub(super) struct Batch {
    pub(super) chat_id: Option<String>,
    pub(super) data: Option<HashMap<String, RawMessage>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawMessage {
    pub(super) id: Option<String>,
    pub(super) role: Option<String>,
    pub(super) content: Option<Value>,
    pub(super) content_blocks: Option<Vec<ContentBlock>>,
    #[serde(default)]
    pub(super) attachments: Vec<BrowserFile>,
    pub(super) created_at: Option<Value>,
    pub(super) timestamp: Option<Value>,
    pub(super) model: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ContentBlock {
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    pub(super) content: Option<String>,
}

/// Validate the chat and preserve caller supplied message ordering.
/// Unknown roles, absent requested messages and empty messages are omitted.
pub fn normalize_batch(
    expected_chat_id: &str,
    requested_ids: &[&str],
    input: &str,
) -> Result<Vec<NormalizedMessage>, NormalizeError> {
    let batch: Batch = serde_json::from_str(input).map_err(|_| NormalizeError::InvalidPayload)?;
    project_batch(expected_chat_id, requested_ids.iter().copied(), batch)
}

pub(super) fn project_batch<'a>(
    expected_chat_id: &str,
    requested_ids: impl Iterator<Item = &'a str>,
    batch: Batch,
) -> Result<Vec<NormalizedMessage>, NormalizeError> {
    if batch.chat_id.as_deref() != Some(expected_chat_id) {
        return Err(NormalizeError::ChatMismatch);
    }
    let data = batch.data.ok_or(NormalizeError::InvalidPayload)?;
    Ok(requested_ids
        .filter_map(|id| {
            data.get(id)
                .and_then(|message| project_message(id, message))
        })
        .collect())
}

/// Project stable provider IDs from the observed list array, rejecting
/// malformed entries and duplicates instead of returning ambiguous addresses.
pub fn normalize_chat_list(input: &Value) -> Result<Vec<ZaiChatRef>, NormalizeError> {
    let values = input.as_array().ok_or(NormalizeError::InvalidPayload)?;
    let mut seen = std::collections::HashSet::with_capacity(values.len());
    let mut chats = Vec::with_capacity(values.len());
    for value in values {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| valid_chat_id(id))
            .ok_or(NormalizeError::InvalidPayload)?;
        if !seen.insert(id) {
            return Err(NormalizeError::InvalidPayload);
        }
        chats.push(ZaiChatRef { id: id.to_owned() });
    }
    Ok(chats)
}

pub(super) fn valid_chat_id(chat_id: &str) -> bool {
    chat_id.len() >= 12
        && chat_id.len() <= 80
        && chat_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

pub(super) fn latest_source_message(
    messages: &[NormalizedMessage],
    role: Role,
) -> Option<SourceMessage> {
    messages.iter().rev().find_map(|message| {
        (message.role == role).then(|| SourceMessage {
            text: message.text.clone(),
            turn_id: None,
            time: message.timestamp.map(|timestamp| timestamp.to_string()),
            partial: None,
            truncated: None,
            message_id: Some(message.id.clone()),
            reply_to_input_id: None,
        })
    })
}

pub(super) fn project_recent_messages(messages: &[NormalizedMessage]) -> RecentMessages {
    normalize_recent(
        latest_source_message(messages, Role::User),
        latest_source_message(messages, Role::Assistant),
    )
}

pub(super) fn update_snapshot_field(hash: &mut Sha256, value: &[u8]) {
    hash.update((value.len() as u64).to_be_bytes());
    hash.update(value);
}

pub(super) fn project_transcript_page(
    principal_id: &str,
    account_scope: &str,
    identity: &CdpTargetIdentity,
    chat_id: &str,
    ordered_ids: &[String],
    batch: &Batch,
) -> Result<TranscriptPage, ZaiReadError> {
    let address = SessionAddress {
        instance: InstanceRef {
            node: NodeRef(identity.node_id.clone()),
            instance_id: identity.instance_id.clone(),
        },
        native_session_id: chat_id.to_owned(),
    };
    let mut snapshot = Sha256::new();
    update_snapshot_field(&mut snapshot, b"agent-herder/zai-transcript/v1");
    update_snapshot_field(&mut snapshot, principal_id.as_bytes());
    update_snapshot_field(&mut snapshot, account_scope.as_bytes());
    update_snapshot_field(&mut snapshot, identity.node_id.as_bytes());
    update_snapshot_field(&mut snapshot, identity.instance_id.as_bytes());
    update_snapshot_field(&mut snapshot, chat_id.as_bytes());
    let data = batch.data.as_ref().ok_or(ZaiReadError::InvalidResponse)?;
    let mut blocks = Vec::new();
    for message_id in ordered_ids {
        update_snapshot_field(&mut snapshot, message_id.as_bytes());
        let Some(message) = data.get(message_id) else {
            update_snapshot_field(&mut snapshot, b"missing-message");
            continue;
        };
        update_snapshot_field(
            &mut snapshot,
            message.id.as_deref().unwrap_or_default().as_bytes(),
        );
        let role = message.role.as_deref().unwrap_or_default();
        update_snapshot_field(&mut snapshot, role.as_bytes());
        if let Some(content) = message.content.as_ref() {
            update_snapshot_field(&mut snapshot, b"untyped-content");
            update_snapshot_field(&mut snapshot, content.to_string().as_bytes());
        }
        if let Some(native_blocks) = message.content_blocks.as_ref() {
            for (index, native_block) in native_blocks.iter().enumerate() {
                update_snapshot_field(&mut snapshot, &(index as u64).to_be_bytes());
                update_snapshot_field(
                    &mut snapshot,
                    native_block.kind.as_deref().unwrap_or_default().as_bytes(),
                );
                update_snapshot_field(
                    &mut snapshot,
                    native_block
                        .content
                        .as_deref()
                        .unwrap_or_default()
                        .as_bytes(),
                );
            }
        }
        if message.id.as_deref() != Some(message_id.as_str()) {
            continue;
        }
        if !matches!(role, "user" | "assistant") {
            continue;
        }
        let source = TranscriptSourceRef {
            session: address.clone(),
            message_id: message_id.clone(),
            turn_id: None,
        };
        if let Some(native_blocks) = message
            .content_blocks
            .as_deref()
            .filter(|native_blocks| !native_blocks.is_empty())
        {
            for (index, native_block) in native_blocks.iter().enumerate() {
                let Some(native_type) =
                    native_block.kind.as_deref().filter(|kind| !kind.is_empty())
                else {
                    continue;
                };
                let mut normalized = normalize_transcript_blocks(
                    &source,
                    [RawTranscriptBlock {
                        native_type: native_type.to_owned(),
                        text: native_block.content.clone(),
                    }],
                );
                if let Some(block) = normalized.first_mut() {
                    block.block_index = Some(index as u32);
                }
                blocks.extend(normalized);
            }
        } else if let Some(text) = message.content.as_ref().and_then(Value::as_str) {
            blocks.push(TranscriptBlock {
                kind: TranscriptBlockKind::Text,
                text: Some(text.to_owned()),
                source,
                block_index: None,
                native_type: None,
                source_field: Some("content".into()),
            });
        }
    }
    let snapshot_hex = snapshot
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let snapshot_id = format!("zai:{snapshot_hex}");
    TranscriptPage::new(principal_id, &snapshot_id, blocks, None, true)
        .map_err(|_| ZaiReadError::InvalidResponse)
}

pub(super) fn project_message(
    requested_id: &str,
    message: &RawMessage,
) -> Option<NormalizedMessage> {
    let id = message.id.as_deref()?;
    if id.is_empty() || id != requested_id {
        return None;
    }
    let role = match message.role.as_deref()? {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        _ => return None,
    };
    let text = message
        .content
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            message.content_blocks.as_ref().map(|blocks| {
                blocks
                    .iter()
                    .filter(|block| matches!(block.kind.as_deref(), Some("text" | "markdown")))
                    .filter_map(|block| block.content.as_deref())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        })
        .unwrap_or_default()
        .trim()
        .to_owned();
    if text.is_empty() && message.attachments.is_empty() {
        return None;
    }
    let timestamp = message
        .created_at
        .as_ref()
        .and_then(Value::as_u64)
        .or_else(|| message.timestamp.as_ref().and_then(Value::as_u64));
    Some(NormalizedMessage {
        id: id.to_owned(),
        role,
        text,
        attachments: message.attachments.clone(),
        timestamp,
        model: message.model.clone(),
    })
}
