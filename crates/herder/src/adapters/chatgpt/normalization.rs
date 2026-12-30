use super::{BrowserAttachment, BrowserFile, NormalizeError, NormalizedMessage, Role, native, reply_text};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Deserialize)]
struct Conversation {
    conversation_id: Option<String>,
    current_node: Option<String>,
    mapping: Option<HashMap<String, Node>>,
    messages: Option<Vec<Message>>,
}

#[derive(Debug, Deserialize)]
struct Node {
    parent: Option<String>,
    message: Option<Message>,
}

#[derive(Debug, Deserialize)]
struct Message {
    id: Option<String>,
    author: Option<Author>,
    recipient: Option<String>,
    channel: Option<String>,
    status: Option<String>,
    end_turn: Option<bool>,
    create_time: Option<f64>,
    metadata: Option<Metadata>,
    content: Option<Content>,
}

#[derive(Debug, Deserialize)]
struct Author {
    role: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Metadata {
    model_slug: Option<String>,
    thinking_effort: Option<String>,
    is_visually_hidden_from_conversation: Option<bool>,
    attachments: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct Content {
    parts: Option<Vec<Value>>,
    text: Option<String>,
}

fn image_part(part: &Value) -> bool {
    matches!(
        part["content_type"].as_str(),
        Some("image" | "image_asset_pointer")
    )
}

fn part_text(part: &Value) -> &str {
    part.as_str()
        .or_else(|| part["text"].as_str())
        .or_else(|| part["content"].as_str())
        .unwrap_or_else(|| {
            if image_part(part) {
                "[Изображение]"
            } else {
                ""
            }
        })
}

fn project_files(message: &Message) -> Vec<BrowserFile> {
    let mut files = Vec::<BrowserFile>::new();
    let mut positions = HashMap::<String, usize>::new();
    let mut add = |id: &str, raw: &Value, image: bool| {
        if !native::native_id(id) {
            return;
        }
        if let Some(&i) = positions.get(id) {
            files[i].image |= image;
            return;
        }
        let meta = &raw["metadata"];
        let name = [
            &raw["name"],
            &raw["filename"],
            &meta["name"],
            &meta["filename"],
        ]
        .into_iter()
        .find(|v| !v.is_null())
        .map_or(Some(id), Value::as_str);
        let mime = [
            &raw["mimeType"],
            &raw["mime_type"],
            &meta["mimeType"],
            &meta["mime_type"],
        ]
        .into_iter()
        .find(|v| !v.is_null())
        .map_or(Some("application/octet-stream"), Value::as_str);
        let (Some(name), Some(mime)) = (name, mime) else {
            return;
        };
        let metadata = BrowserAttachment {
            name: name.into(),
            mime_type: mime.into(),
            data_base64: String::new(),
        };
        if metadata.validate().is_ok() {
            positions.insert(id.to_owned(), files.len());
            files.push(BrowserFile {
                id: id.into(),
                name: metadata.name,
                mime_type: metadata.mime_type,
                image,
            });
        }
    };
    if let Some(records) = message
        .metadata
        .as_ref()
        .and_then(|m| m.attachments.as_ref())
        .and_then(Value::as_array)
    {
        for raw in records {
            if let Some(id) = raw["id"].as_str().or_else(|| raw["file_id"].as_str()) {
                add(id, raw, false);
            }
        }
    }
    if let Some(parts) = message.content.as_ref().and_then(|c| c.parts.as_ref()) {
        for part in parts.iter().filter(|p| image_part(p)) {
            if let Some(id) = part["asset_pointer"].as_str().and_then(|pointer| {
                pointer
                    .strip_prefix("file-service://")
                    .or_else(|| pointer.strip_prefix("sediment://"))
            }) {
                add(id, part, true);
            }
        }
    }
    files
}

/// Validate identity and project only the selected conversation branch.
/// Assistant analysis/tool messages are excluded; source ordering is retained.
pub fn normalize_conversation(
    expected_id: &str,
    input: &str,
) -> Result<Vec<NormalizedMessage>, NormalizeError> {
    let conversation: Conversation =
        serde_json::from_str(input).map_err(|_| NormalizeError::MissingMapping)?;
    let actual_id = conversation
        .conversation_id
        .as_deref()
        .ok_or(NormalizeError::MissingConversationId)?;
    if actual_id != expected_id {
        return Err(NormalizeError::ConversationMismatch);
    }
    let newest: Vec<_> = if let Some(messages) = &conversation.messages {
        messages.iter().rev().take(1024).collect()
    } else {
        let mapping = conversation
            .mapping
            .as_ref()
            .ok_or(NormalizeError::MissingMapping)?;
        let mut cursor = conversation.current_node.as_deref();
        if cursor.is_none() && !mapping.is_empty() {
            // Older linear fixtures can omit current_node. A fork without
            // a selected tip has no unambiguous current conversation.
            let parents: std::collections::HashSet<_> = mapping
                .values()
                .filter_map(|n| n.parent.as_deref())
                .collect();
            let mut leaves = mapping
                .keys()
                .map(String::as_str)
                .filter(|id| !parents.contains(id));
            cursor = Some(leaves.next().ok_or(NormalizeError::MissingMapping)?);
            if leaves.next().is_some() {
                return Err(NormalizeError::MissingMapping);
            }
        }
        let mut messages = Vec::new();
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = cursor {
            if seen.len() == 1024 {
                break;
            }
            if !seen.insert(id) {
                return Err(NormalizeError::MissingMapping);
            }
            let node = mapping.get(id).ok_or(NormalizeError::MissingMapping)?;
            messages.extend(node.message.as_ref());
            cursor = node.parent.as_deref();
        }
        messages
    };
    let mut projected = newest
        .into_iter()
        .filter_map(project_message)
        .take(180)
        .collect::<Vec<_>>();
    let mut used = 2;
    let budget = 512 * 1024;
    let mut latest = [false; 2];
    let mut keep = vec![false; projected.len()];
    let sizes: Vec<_> = projected
        .iter()
        .map(|m| {
            serde_json::to_vec(m)
                .map(|v| v.len() + 1)
                .map_err(|_| NormalizeError::MissingMapping)
        })
        .collect::<Result<_, _>>()?;
    for (index, message) in projected.iter().enumerate() {
        let slot = usize::from(message.role == Role::Assistant);
        if !latest[slot] {
            latest[slot] = true;
            keep[index] = true;
            used += sizes[index];
        }
    }
    if used > budget {
        return Err(NormalizeError::ContextTooLarge);
    }
    for (take, size) in keep.iter_mut().zip(sizes) {
        if *take {
            continue;
        }
        if used + size > budget {
            break;
        }
        used += size;
        *take = true;
    }
    let mut keep = keep.into_iter();
    projected.retain(|_| keep.next() == Some(true));
    projected.reverse();
    Ok(projected)
}

fn project_message(message: &Message) -> Option<NormalizedMessage> {
    let id = message.id.as_ref()?.trim();
    if id.is_empty()
        || message
            .metadata
            .as_ref()
            .and_then(|m| m.is_visually_hidden_from_conversation)
            == Some(true)
    {
        return None;
    }
    let role = match message.author.as_ref()?.role.as_deref()? {
        "user" => Role::User,
        "assistant" => {
            if message
                .channel
                .as_deref()
                .is_some_and(|channel| !matches!(channel, "final" | "commentary"))
                || message
                    .recipient
                    .as_deref()
                    .is_some_and(|recipient| recipient != "all")
            {
                return None;
            }
            Role::Assistant
        }
        _ => return None,
    };
    let content = message.content.as_ref();
    let text = content
        .and_then(|content| content.parts.as_ref())
        .map(|parts| parts.iter().map(part_text).collect::<Vec<_>>().join("\n"))
        .or_else(|| content.and_then(|content| content.text.clone()))
        .unwrap_or_default()
        .trim()
        .to_owned();
    let (text, attachments) = (reply_text::unwrap_escape(&role, text), project_files(message));
    if text.is_empty() && attachments.is_empty() {
        return None;
    }
    Some(NormalizedMessage { question: None,
        id: id.to_owned(),
        role,
        text,
        attachments,
        create_time: message.create_time,
        phase: message.channel.clone(),
        completion_status: message.status.clone(),
        end_turn: message.end_turn, tools: None,
        effort: message.metadata.as_ref().and_then(|metadata| metadata.thinking_effort.clone()),
        model: message
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.model_slug.clone()),
    })
}
