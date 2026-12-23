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

/// The refusal text of a rejected attachment list. Each reason names what is wrong.
pub fn refusal_reason(error: &Error) -> String {
    match error {
        Error::Images(Fault::Attachment(index)) => {
            format!("Вложение {index} не содержит путь к файлу: команда не отправлена.")
        }
        Error::Images(Fault::NotAList) => "Вложения должны быть списком: команда не отправлена.".to_owned(),
        Error::NoPayload => "Конверт ZCode не содержит payload для вложений: команда не отправлена.".to_owned(),
    }
}

/// Pure check of the attachment list before the journal is written or the session is restored.
/// It applies the same rule as `with_attachments`, so a list that passes here cannot be refused
/// by the envelope seam later.
pub fn check(images: &Value) -> Result<(), Error> {
    send_plan::attachment_payload(images).map(|_| ()).map_err(Error::Images)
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
