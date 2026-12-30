//! Claude Code's owned stream-json control channel, pinned to Agent SDK
//! 0.3.207 / Code 2.1.207. AskUserQuestion is a typed question, not permission
//! approval. The caller must own the process/turn and authorize the human
//! answer separately; this dispatcher owns its writer for that connection.
//! No native success is inferred from writing a control_response.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
};

const MAX_REQUESTS: usize = 128;
const MAX_PENDING: usize = 8;
// The stream carries ordinary tool and result data as well as question
// control. The larger stream budget never increases question authority.
pub(super) const MAX_STREAM_FRAME: usize = 4 * 1024 * 1024;
pub(super) const MAX_QUESTION_FRAME: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionScope {
    pub principal: String,
    pub instance: String,
    pub session: String,
    pub turn: String,
    /// Unique to the already-owned process/stdio generation; never reused.
    pub connection: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionField {
    pub id: String,
    pub question: String,
    pub header: String,
    pub options: Vec<String>,
    pub descriptions: Vec<String>,
    // The pinned SDK can represent free text, but this initial dispatcher
    // accepts only explicit structured selections.
    pub allow_free_text: bool,
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingQuestion {
    pub id: String,
    pub fields: Vec<QuestionField>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlEvent {
    Pending(PendingQuestion),
    NativeCancelled(String),
    NativeResolved(String),
    AlreadyObserved,
    /// Not an AskUserQuestion; the normal permission handler still owns it.
    Other,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionError {
    InvalidScope,
    InvalidFrame,
    AmbiguousRequest,
    TooManyRequests,
    NotPending,
    InvalidAnswer,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchOutcome {
    /// Exactly one response was written and flushed to the owned stream;
    /// the provider has not yet returned verified native result evidence.
    WrittenAwaitingReadback,
    /// The frame may have been partly or wholly delivered. Never replay it.
    WriteUnconfirmed,
}

#[derive(Deserialize)]
struct NativeField {
    question: String,
    header: String,
    options: Vec<NativeOption>,
    #[serde(rename = "multiSelect")]
    multi_select: bool,
}

#[derive(Deserialize)]
struct NativeOption {
    label: String,
    description: String,
}

struct Submitted {
    visible_id: String,
    request_id: String,
    updated_input: Value,
}

struct Pending {
    visible: PendingQuestion,
    request_id: String,
    tool_use_id: String,
    questions: Value,
}

fn bounded(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn wire_id(value: &Value) -> Result<&str, QuestionError> {
    value.as_str().filter(|v| bounded(v, 512)).ok_or(QuestionError::InvalidFrame)
}
fn opaque_id(scope: &QuestionScope, request_id: &str, tool_use_id: &str) -> String {
    let identity = json!([&scope.principal,&scope.instance,&scope.session,&scope.turn,
        &scope.connection,request_id,tool_use_id]);
    let digest = Sha256::digest(identity.to_string().as_bytes());
    format!("claude:{}", digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>())
}

fn parse_pending(scope: &QuestionScope, frame: &Value) -> Result<Pending, QuestionError> {
    let request_id = wire_id(&frame["request_id"])?;
    let request = &frame["request"];
    let tool_use_id = wire_id(&request["tool_use_id"])?;
    let input = &request["input"];
    let supplied = |key| input.get(key).is_some_and(|value| {
        !value.is_null() && !value.as_object().is_some_and(|map| map.is_empty())
    });
    if !input.is_object() || supplied("answers") || supplied("annotations") {
        // Never allow a pre-filled or replayed answer to authorize itself.
        return Err(QuestionError::InvalidFrame);
    }
    let questions = input["questions"].clone();
    let native: Vec<NativeField> = serde_json::from_value(questions.clone())
        .map_err(|_| QuestionError::InvalidFrame)?;
    if native.is_empty() || native.len() > 4 {
        return Err(QuestionError::InvalidFrame);
    }
    let mut names = BTreeSet::new();
    let mut fields = Vec::new();
    for (index, field) in native.into_iter().enumerate() {
        if !bounded(&field.question, 4096) || !bounded(&field.header, 128)
            || !names.insert(field.question.clone()) || !(2..=4).contains(&field.options.len()) {
            return Err(QuestionError::InvalidFrame);
        }
        let mut labels = BTreeSet::new();
        let mut options = Vec::new();
        let mut descriptions = Vec::new();
        for option in field.options {
            if !bounded(&option.label, 256) || !bounded(&option.description, 4096)
                || !labels.insert(option.label.clone())
                // SDK 0.3.207 encodes multi-select answers as comma-separated
                // strings. Ambiguous labels are not safely representable.
                || (field.multi_select && option.label.contains(',')) {
                return Err(QuestionError::InvalidFrame);
            }
            options.push(option.label);
            descriptions.push(option.description);
        }
        fields.push(QuestionField {
            id: format!("q{}", index + 1), question: field.question, header: field.header,
            options, descriptions, allow_free_text: false, multi_select: field.multi_select,
        });
    }
    Ok(Pending {
        visible: PendingQuestion { id: opaque_id(scope, request_id, tool_use_id), fields },
        request_id: request_id.to_owned(), tool_use_id: tool_use_id.to_owned(), questions,
    })
}

fn answer_input(
    pending: &Pending,
    answers: &BTreeMap<String, Vec<String>>,
) -> Result<Value, QuestionError> {
    if answers.len() != pending.visible.fields.len() {
        return Err(QuestionError::InvalidAnswer);
    }
    let mut mapped = BTreeMap::new();
    for field in &pending.visible.fields {
        let selections = answers.get(&field.id).ok_or(QuestionError::InvalidAnswer)?;
        let unique: BTreeSet<_> = selections.iter().collect();
        if selections.is_empty() || unique.len() != selections.len()
            || (!field.multi_select && selections.len() != 1)
            || selections.iter().any(|label| !field.options.contains(label)) {
            return Err(QuestionError::InvalidAnswer);
        }
        mapped.insert(field.question.clone(), selections.join(", "));
    }
    Ok(json!({"questions":pending.questions,"answers":mapped}))
}

/// One exact owned stream. Creating this object never starts a CLI or session;
/// the adapter must pass its existing process's input writer. The same object
/// observes that process's output and emits the callback response on its input.
pub struct QuestionDispatcher<W: Write> {
    scope: QuestionScope,
    writer: W,
    pending: BTreeMap<String, Pending>,
    retired: BTreeSet<String>,
    retired_tool_ids: BTreeSet<String>,
    submitted: BTreeMap<String, Submitted>,
    closed: bool,
}

impl<W: Write> QuestionDispatcher<W> {
    pub fn new(scope: QuestionScope, writer: W) -> Result<Self, QuestionError> {
        if [&scope.principal, &scope.instance, &scope.session, &scope.turn, &scope.connection]
            .iter().any(|v| !bounded(v, 512)) {
            return Err(QuestionError::InvalidScope);
        }
        Ok(Self { scope, writer, pending: BTreeMap::new(), retired: BTreeSet::new(), retired_tool_ids: BTreeSet::new(),
            submitted: BTreeMap::new(), closed: false })
    }

    /// The transport supplies a single bounded real JSONL frame, not text
    /// synthetically inferred from the assistant's transcript.
    pub fn observe(&mut self, frame: &[u8]) -> Result<ControlEvent, QuestionError> {
        if self.closed {
            return Err(QuestionError::Closed);
        }
        if frame.len() > MAX_STREAM_FRAME {
            return Err(QuestionError::InvalidFrame);
        }
        let value: Value = serde_json::from_slice(frame).map_err(|_| QuestionError::InvalidFrame)?;
        self.observe_value(&value, frame.len())
    }

    pub(super) fn observe_value(&mut self, value: &Value, frame_len: usize) -> Result<ControlEvent, QuestionError> {
        if self.closed {
            return Err(QuestionError::Closed);
        }
        let question = value["type"] == "control_request" && value["request"]["subtype"] == "can_use_tool"
            && value["request"]["tool_name"] == "AskUserQuestion";
        if frame_len > MAX_STREAM_FRAME
            || (frame_len > MAX_QUESTION_FRAME && (question || value["type"] == "control_cancel_request")) {
            return Err(QuestionError::InvalidFrame);
        }
        // Pinned SDKUserMessage.tool_use_result carries the tool's complete
        // typed output. A matching typed result proves the answer was read;
        // text-only or mismatched output is not evidence.
        if frame_len <= MAX_QUESTION_FRAME && value["type"] == "user"
            && value["session_id"].as_str() == Some(self.scope.session.as_str())
            && value["message"]["role"] == "user" {
            let matched = value["message"]["content"].as_array().and_then(|results|
                self.submitted.iter().find_map(|(id,submitted)| {
                    let exact = results.iter().filter(|row| row["type"] == "tool_result"
                        && row["tool_use_id"].as_str() == Some(id.as_str())).collect::<Vec<_>>();
                    (exact.len() == 1
                        && exact[0].get("is_error").is_none_or(|error| error.as_bool()==Some(false))
                        && value["tool_use_result"]["questions"] == submitted.updated_input["questions"]
                        && value["tool_use_result"]["answers"] == submitted.updated_input["answers"])
                        .then(|| (id.clone(),submitted.visible_id.clone()))
                }));
            if let Some((native,visible))=matched {
                self.submitted.remove(&native);
                return Ok(ControlEvent::NativeResolved(visible));
            }
        }
        if !question && value["type"] != "control_cancel_request" && value["type"] != "result" {
            return Ok(ControlEvent::Other);
        }
        if let Some(session) = value.get("session_id") {
            if session.as_str() != Some(self.scope.session.as_str()) {
                return Err(QuestionError::InvalidScope);
            }
        }
        if value["type"] == "control_cancel_request" {
            let request = wire_id(&value["request_id"])?;
            if let Some(pending) = self.pending.remove(request) {
                self.retired.insert(request.to_owned());
                self.retired_tool_ids.insert(pending.tool_use_id);
                return Ok(ControlEvent::NativeCancelled(pending.visible.id));
            }
            let submitted = self.submitted.iter()
                .find(|(_, value)| value.request_id == request)
                .map(|(id, value)| (id.clone(), value.visible_id.clone()));
            if let Some((id,visible))=submitted {
                self.submitted.remove(&id);
                return Ok(ControlEvent::NativeCancelled(visible));
            }
            // Cancellation can arrive before a replayed request.
            if self.pending.len() + self.retired.len() < MAX_REQUESTS {
                self.retired.insert(request.to_owned());
            }
            return Ok(ControlEvent::Other);
        }
        if value["type"] == "result" && value["session_id"].as_str() == Some(self.scope.session.as_str())
            && !lost_jobs_report(value) {
            // Terminal native turn observation cancels the stale UI forms.
            // The report of jobs lost with a former process is not one.
            self.close();
            return Ok(ControlEvent::Closed);
        }
        if !question {
            return Ok(ControlEvent::Other);
        }
        let pending = parse_pending(&self.scope, value)?;
        if self.retired.contains(&pending.request_id) || self.retired_tool_ids.contains(&pending.tool_use_id) {
            return Ok(ControlEvent::AlreadyObserved);
        }
        if let Some(original) = self.pending.get(&pending.request_id) {
            if original.tool_use_id == pending.tool_use_id && original.questions == pending.questions {
                return Ok(ControlEvent::AlreadyObserved);
            }
            // Contradictory identity on this owned stream invalidates its
            // pending projection. Never answer the formerly displayed form.
            self.close();
            return Err(QuestionError::AmbiguousRequest);
        }
        if self.pending.values().any(|p| p.tool_use_id == pending.tool_use_id) {
            self.close();
            return Err(QuestionError::AmbiguousRequest);
        }
        if self.pending.len() >= MAX_PENDING || self.pending.len() + self.retired.len() >= MAX_REQUESTS {
            return Err(QuestionError::TooManyRequests);
        }
        let visible = pending.visible.clone();
        self.pending.insert(pending.request_id.clone(),pending);
        Ok(ControlEvent::Pending(visible))
    }

    pub fn questions(&self) -> impl Iterator<Item = &PendingQuestion> {
        self.pending.values().map(|pending| &pending.visible)
    }

    fn exact(&self, scope: &QuestionScope, id: &str) -> Result<&Pending, QuestionError> {
        if self.closed { return Err(QuestionError::Closed); }
        if scope != &self.scope { return Err(QuestionError::InvalidScope); }
        self.pending.values().find(|p| p.visible.id == id).ok_or(QuestionError::NotPending)
    }

    /// An authenticated owner selects options for the exact question and
    /// exact live process generation. Missing/foreign fields never write.
    pub fn answer(
        &mut self, scope: &QuestionScope, id: &str, selections: &BTreeMap<String, Vec<String>>,
    ) -> Result<DispatchOutcome, QuestionError> {
        let pending = self.exact(scope,id)?;
        let updated = answer_input(pending,selections)?;
        let request_id = pending.request_id.clone();
        let result = json!({
            "behavior":"allow","updatedInput":updated,"toolUseID":pending.tool_use_id
        });
        self.dispatch(request_id,result)
    }

    /// An explicit authenticated owner decline, not an automatic expiry or
    /// permission policy. It addresses only the pending AskUserQuestion.
    pub fn decline(&mut self, scope: &QuestionScope, id: &str) -> Result<DispatchOutcome, QuestionError> {
        let pending = self.exact(scope,id)?;
        let request_id = pending.request_id.clone();
        let result = json!({"behavior":"deny","message":"User declined the question","toolUseID":pending.tool_use_id});
        self.dispatch(request_id,result)
    }

    fn dispatch(&mut self, request_id: String, result: Value) -> Result<DispatchOutcome, QuestionError> {
        let frame = json!({"type":"control_response","response":{
            "subtype":"success","request_id":request_id,"response":result
        }});
        let mut encoded = serde_json::to_vec(&frame).map_err(|_| QuestionError::InvalidFrame)?;
        encoded.push(b'\n');
        if encoded.len() > MAX_QUESTION_FRAME {
            return Err(QuestionError::InvalidFrame);
        }
        // Retire BEFORE the first possible write; an ambiguous result cannot
        // ever get a second response from the same dispatcher.
        let sent = self.pending.remove(&request_id).ok_or(QuestionError::NotPending)?;
        self.retired_tool_ids.insert(sent.tool_use_id.clone());
        self.retired.insert(request_id.clone());
        if frame["response"]["response"]["behavior"] == "allow" {
            self.submitted.insert(sent.tool_use_id,Submitted {
                visible_id: sent.visible.id, request_id,
                updated_input: frame["response"]["response"]["updatedInput"].clone(),
            });
        }
        Ok(match self.writer.write_all(&encoded).and_then(|_| self.writer.flush()) {
            Ok(()) => DispatchOutcome::WrittenAwaitingReadback,
            Err(_) => DispatchOutcome::WriteUnconfirmed,
        })
    }

    /// Unapproved ordinary tool requests on the non-interactive worker keep
    /// the pre-existing refusal policy. Never use this method for a question.
    pub fn deny_nonquestion_permission(&mut self, frame: &Value) -> Result<DispatchOutcome,QuestionError> {
        if self.closed {return Err(QuestionError::Closed);}
        if frame["type"] != "control_request" || frame["request"]["subtype"] != "can_use_tool"
            || frame["request"]["tool_name"] == "AskUserQuestion"
            || frame["request"]["tool_name"].as_str().is_none_or(|name| !bounded(name,256)) {
            return Err(QuestionError::InvalidFrame);
        }
        if frame.get("session_id").is_some_and(|id| id.as_str()!=Some(self.scope.session.as_str())) {
            return Err(QuestionError::InvalidScope);
        }
        let request_id=wire_id(&frame["request_id"])?;
        let tool_use_id=wire_id(&frame["request"]["tool_use_id"])?;
        if self.retired.contains(request_id) || self.retired_tool_ids.contains(tool_use_id) {
            return Err(QuestionError::NotPending);
        }
        if self.pending.contains_key(request_id) || self.pending.values().any(|p|p.tool_use_id==tool_use_id) {
            self.close();
            return Err(QuestionError::AmbiguousRequest);
        }
        if self.pending.len()+self.retired.len()>=MAX_REQUESTS {return Err(QuestionError::TooManyRequests);}
        let response=json!({"type":"control_response","response":{"subtype":"success",
            "request_id":request_id,"response":{"behavior":"deny","message":"Tool not approved by worker policy","toolUseID":tool_use_id}}});
        let mut bytes=serde_json::to_vec(&response).map_err(|_|QuestionError::InvalidFrame)?;
        bytes.push(b'\n');
        self.retired.insert(request_id.to_owned());
        self.retired_tool_ids.insert(tool_use_id.to_owned());
        Ok(match self.writer.write_all(&bytes).and_then(|_|self.writer.flush()){
            Ok(())=>DispatchOutcome::WrittenAwaitingReadback,
            Err(_)=>DispatchOutcome::WriteUnconfirmed,
        })
    }

    /// Exact owned process death/transport closure: no later answer is sent.
    /// No time-based auto-approval or denial exists in this layer.
    pub fn close(&mut self) {
        self.closed = true;
        self.pending.clear();
        self.submitted.clear();
    }
}

/// On `--resume` a CLI whose former process left background jobs first reports
/// them as an empty result of its own (Claude Code 2.1.333). It is not the end
/// of our turn: a second system/init and the real answer follow.
pub(crate) fn lost_jobs_report(frame: &Value) -> bool {
    frame["type"] == "result" && frame["origin"]["kind"] == "task-notification"
}

#[cfg(test)]
mod tests;
