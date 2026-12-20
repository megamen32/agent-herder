//! Native `attachments` for a Writer conversation envelope (TS `sendConversationInput`
//! image path). Pure: the envelope itself is built in `queue/delivery.rs`, which may not
//! grow, so the Writer hook is one call to `with_attachments` at the envelope seam.
use super::send_plan::{self, Fault};
use serde_json::Value;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Images(Fault),
    /// The envelope has no object `payload` to carry the attachments.
    NoPayload,
}

/// Adds `payload.attachments` when `images` holds at least one entry. Empty or absent
/// images leave the envelope untouched.
pub fn with_attachments(mut envelope: Value, images: &Value) -> Result<Value, Error> {
    let Some(list) = send_plan::attachment_payload(images).map_err(Error::Images)? else {
        return Ok(envelope);
    };
    let payload = envelope
        .get_mut("payload")
        .and_then(Value::as_object_mut)
        .ok_or(Error::NoPayload)?;
    payload.insert("attachments".into(), list);
    Ok(envelope)
}
