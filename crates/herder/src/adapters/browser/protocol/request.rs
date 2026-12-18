//! Browser RPC request validation and response framing.

use super::*;
use serde_json::Value;
use std::io;
use tokio::io::{AsyncWrite, AsyncWriteExt};

pub(super) fn request(value: &Value) -> Result<(&Value, &str, &Value), RpcError> {
    let id = &value["id"];
    if value["jsonrpc"] != "2.0"
        || !(id.is_number() || id.as_str().is_some_and(|s| s.len() <= 512))
        || value.get("params").is_some_and(|p| !p.is_object())
    {
        return Err(RpcError::Protocol);
    }
    Ok((
        id,
        value["method"].as_str().ok_or(RpcError::Protocol)?,
        &value["params"],
    ))
}

pub(super) async fn write_response(
    output: &mut (impl AsyncWrite + Unpin),
    id: &Value,
    response: Value,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&response)?;
    if bytes.len() >= MAX_FRAME {
        bytes = serde_json::to_vec(&RpcError::TooLarge.frame(id))?;
    }
    bytes.push(b'\n');
    output.write_all(&bytes).await?;
    output.flush().await
}
