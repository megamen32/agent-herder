//! Send-option parsing for browser turns.

use super::super::{BrowserAttachment, Provider, validate_attachments};
use super::*;
use serde::Deserialize;
use serde_json::Value;

pub(super) fn send_options(
    provider: Provider,
    options: &Value,
) -> Result<(&str, &str, Vec<BrowserAttachment>), RpcError> {
    let options = options.as_object().ok_or(RpcError::Invalid)?;
    if options.keys().any(|key| {
        !matches!(
            key.as_str(),
            "message"
                | "attachments"
                | "inputId"
                | "queue"
                | "activeTurnOnly"
                | "steer"
                | "start"
                | "model"
        )
    }) || ["activeTurnOnly", "start", "steer"].iter().any(|key| {
        options
            .get(*key)
            .is_some_and(|v| v.as_bool() != Some(false))
    }) || options
        .get("queue")
        .is_some_and(|v| v.as_bool() != Some(true))
    {
        return Err(RpcError::Invalid);
    }
    let files = options
        .get("attachments")
        .map(Vec::<BrowserAttachment>::deserialize)
        .transpose()
        .map_err(|_| RpcError::Invalid)?
        .unwrap_or_default();
    validate_attachments(&files).map_err(|_| RpcError::Invalid)?;
    let text = options
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| {
            s.encode_utf16().count() <= provider.message_units()
                && match provider {
                    Provider::Zai => crate::domain::attachment::has_browser_caption(s),
                    Provider::ChatGpt | Provider::DeepSeek => {
                        !files.is_empty() || !s.trim().is_empty()
                    }
                }
        })
        .ok_or(RpcError::Invalid)?;
    let input = options
        .get("inputId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
        .ok_or(RpcError::Invalid)?;
    Ok((text, input, files))
}
