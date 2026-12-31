//! The effect edge of the send journal: `getMessageAdmission` reads it without a browser (only a send whose runner died
//! around its click is settled by one read of its chat), and a send writes it around its click. Every journal failure
//! falls back to what the runner did before it had one.
use super::super::{
    BrowserAttachment, Config, Provider,
    drafts::{Landed, Mark, Resend, SendRecord, SendState, admission, before_send, payload_hash},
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

/// `getMessageAdmission`: what the journals say about one input. It reads no page, except to settle a send whose runner
/// died around its click.
pub(super) async fn lookup(config: &Config, params: &Value) -> Result<Value, RpcError> {
    let id = session_id(params)?;
    let input = input_id(params)?;
    let Ok(record) = Sessions::store(config).sent(id, input) else {
        return Ok(json!({"state":"unknown","pending":true}));
    };
    let record = settle(config, id, record).await;
    let settled = match (&record, Sessions::draft_receipt(config, id, input)) {
        (Some(SendRecord { state: SendState::Accepted, .. }), _) | (_, None) => record,
        (_, Some(message)) => Some(SendRecord {
            session: id.into(), input: input.into(), payload: String::new(), state: SendState::Accepted, message: Some(message), mark: None,
        }),
    };
    Ok(admission(config.provider.name(), id, input, settled.as_ref()))
}

/// The answer to a send of an input the journal already holds, given before any tab is touched; none when it may click.
pub(super) async fn journaled(config: &Config, params: &Value) -> Option<Value> {
    let id = session_id(params).ok()?;
    let (text, key, files) = send_options(config.provider, &params["options"]).ok()?;
    let prior = settle(config, id, Sessions::store(config).sent(id, key).ok()?).await;
    let mut result = json!({"inputId":key,"sessionId":id,"harness":config.provider.name()});
    let fields = match before_send(prior.as_ref(), &payload(text, &files)) {
        Resend::Fresh => return None,
        Resend::Repeat(message) => json!({"ok":true,"admitted":true,"admission":"accepted","nativeInputMessageId":message}),
        Resend::Conflict => json!({"ok":false,"notSubmitted":true,"admission":"not_submitted","reason":"input_reused"}),
        Resend::Unknown => json!({"ok":false,"admissionUnknown":true,"retryable":false,"admission":"unknown"}),
    };
    result.as_object_mut()?.extend(fields.as_object()?.clone());
    Some(result)
}

/// A send still `Sending` whose click was marked is settled by one read of its chat. A chat that cannot be read, or
/// says nothing sure, leaves the record as it was: unknown, and never a second click.
async fn settle(config: &Config, id: &str, record: Option<SendRecord>) -> Option<SendRecord> {
    let record = record?;
    let Some(mark) = record.mark.as_ref().filter(|_| record.state == SendState::Sending) else { return Some(record) };
    // On the heap: in a debug build this read is a large state machine, and inline it made the runner's dispatch future
    // overflow the stack of a test that drives a connection on an ordinary thread.
    let read = Box::pin(async {
        let mut sessions = Sessions::for_request(config, id, false).await?;
        let landed = sessions.landed(config, id, mark).await;
        sessions.close().await;
        landed
    })
    .await;
    let settled = match read {
        Ok(Landed::There(message)) => SendRecord { state: SendState::Accepted, message: Some(message), mark: None, ..record },
        Ok(Landed::Absent) => SendRecord { state: SendState::NotSubmitted, message: None, mark: None, ..record },
        Ok(Landed::Unknown) | Err(_) => return Some(record),
    };
    Journal::put(config, &settled);
    Some(settled)
}

/// The journal row of one send in flight.
pub(in crate::adapters::browser) struct Journal(Option<SendRecord>);

impl Journal {
    /// Written before the click: a runner that dies in the middle leaves an unknown outcome, never a second click.
    pub(super) fn start(config: &Config, id: &str, input: &str, text: &str, files: &[BrowserAttachment]) -> Self {
        let record = (config.provider == Provider::ChatGpt).then(|| SendRecord {
            session: id.into(), input: input.into(), payload: payload(text, files), state: SendState::Sending, message: None, mark: None,
        });
        let journal = Self(record);
        journal.write(config);
        journal
    }

    /// Written once the page listed the chat's prompts and before anything is typed: one read of the chat settles the
    /// send when no receipt comes. The text is kept as a hash. A chat without prompts is marked too: its send is as
    /// lost as any other when the runner dies at the click.
    pub(in crate::adapters::browser) fn mark(&self, config: &Config, before: &[String], text: &str) {
        if let Some(record) = &self.0 {
            Self::put(config, &SendRecord { mark: Some(Mark::new(before, text)), ..record.clone() });
        }
    }

    pub(super) fn settle(mut self, config: &Config, state: SendState, message: Option<&str>) {
        if let Some(record) = &mut self.0 {
            record.state = state;
            record.message = message.map(Into::into);
            record.mark = None;
        }
        self.write(config);
    }

    fn write(&self, config: &Config) {
        if let Some(record) = &self.0 { Self::put(config, record); }
    }

    /// A journal that cannot be written is no reason to refuse a send: said in the diag, that is all.
    fn put(config: &Config, record: &SendRecord) {
        if let Err(error) = Sessions::store(config).note_send(record) {
            crate::adapters::chatgpt::diag_emit(&format!("chatgpt send journal not written: {error}"));
        }
    }
}
