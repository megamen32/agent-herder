//! Intent and admission types for the durable task store.

/// Caller-provided hash must describe the canonical payload for this request.
pub struct NewIntent<'a> {
    pub intent_id: &'a str,
    pub task_id: &'a str,
    pub principal: &'a str,
    pub target: &'a str,
    pub request_key: &'a str,
    pub payload_hash: &'a str,
    pub now: &'a str,
    pub retain_until: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PrepareResult {
    Created { intent_id: String, task_id: String },
    Existing { intent_id: String, task_id: String },
    Conflict { intent_id: String, task_id: String },
}

#[derive(Debug, PartialEq, Eq)]
pub enum EventAdmission {
    Admitted,
    AlreadyAdmitted,
    Conflict,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SettingAdmission {
    Stored,
    Existing,
    Conflict,
}
