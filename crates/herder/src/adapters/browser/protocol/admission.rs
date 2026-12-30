//! The effect edge of the send journal: `getMessageAdmission` reads it without a browser, and a send writes it around its
//! click. Every journal failure falls back to what the runner did before it had one.
use super::super::{
    BrowserAttachment, Config, Provider,
    drafts::{Resend, SendRecord, SendState, admission, before_send, payload_hash},
    sessions::Sessions,
};
use super::{RpcError, send_options, session_id};
use serde_json::{Value, json};

fn payload(text: &str, files: &[BrowserAttachment]) -> String {
    let parts: Vec<_> = files.iter().map(|f| (f.name.as_str(), f.mime_type.as_str(), f.data_base64.as_str())).collect();
    payload_hash(text, &parts)
}

fn input_id(params: &Value) -> Result<&str, RpcError> {
    params["inputId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .ok_or(RpcError::Invalid)
}

/// `getMessageAdmission`: what the journals say about one input. It reads no page.
pub(super) fn lookup(config: &Config, params: &Value) -> Result<Value, RpcError> {
    let id = session_id(params)?;
    let input = input_id(params)?;
    let Ok(record) = Sessions::store(config).sent(id, input) else {
        return Ok(json!({"state":"unknown","pending":true}));
    };
    let settled = match (&record, Sessions::draft_receipt(config, id, input)) {
        (Some(SendRecord { state: SendState::Accepted, .. }), _) | (_, None) => record,
        (_, Some(message)) => Some(SendRecord {
            session: id.into(), input: input.into(), payload: String::new(), state: SendState::Accepted, message: Some(message),
        }),
    };
    Ok(admission(config.provider.name(), id, input, settled.as_ref()))
}

/// The answer to a send of an input the journal already holds, given before any tab is touched; none when it may click.
pub(super) fn journaled(config: &Config, params: &Value) -> Option<Value> {
    let id = session_id(params).ok()?;
    let (text, key, files) = send_options(config.provider, &params["options"]).ok()?;
    let prior = Sessions::store(config).sent(id, key).ok()??;
    let mut result = json!({"inputId":key,"sessionId":id,"harness":config.provider.name()});
    let fields = match before_send(Some(&prior), &payload(text, &files)) {
        Resend::Fresh => return None,
        Resend::Repeat(message) => json!({"ok":true,"admitted":true,"admission":"accepted","nativeInputMessageId":message}),
        Resend::Conflict => json!({"ok":false,"notSubmitted":true,"admission":"not_submitted","reason":"input_reused"}),
        Resend::Unknown => json!({"ok":false,"admissionUnknown":true,"retryable":false,"admission":"unknown"}),
    };
    result.as_object_mut()?.extend(fields.as_object()?.clone());
    Some(result)
}

/// The journal row of one send in flight.
pub(super) struct Journal(Option<SendRecord>);

impl Journal {
    /// Written before the click: a runner that dies in the middle leaves an unknown outcome, never a second click.
    pub(super) fn start(config: &Config, id: &str, input: &str, text: &str, files: &[BrowserAttachment]) -> Self {
        let record = (config.provider == Provider::ChatGpt).then(|| SendRecord {
            session: id.into(), input: input.into(), payload: payload(text, files), state: SendState::Sending, message: None,
        });
        let journal = Self(record);
        journal.write(config);
        journal
    }

    pub(super) fn settle(mut self, config: &Config, state: SendState, message: Option<&str>) {
        if let Some(record) = &mut self.0 {
            record.state = state;
            record.message = message.map(Into::into);
        }
        self.write(config);
    }

    fn write(&self, config: &Config) {
        if let Some(record) = &self.0
            && let Err(error) = Sessions::store(config).note_send(record)
        {
            crate::adapters::chatgpt::diag_emit(&format!("chatgpt send journal not written: {error}"));
        }
    }
}
