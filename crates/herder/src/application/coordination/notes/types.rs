use super::*;

#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Scope {
    Global,
    #[default]
    Workspace,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Working,
    Avoid,
    Handoff,
    Info,
    Question,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Filter {
    #[serde(default)]
    pub(super) scope: Scope,
    pub(super) host_id: Option<String>,
    pub(super) cwd: Option<String>,
    pub(super) path: Option<String>,
    pub(super) author_session_id: Option<String>,
    #[serde(default)]
    pub(super) include_closed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Create {
    #[serde(flatten)]
    pub(super) filter: Filter,
    pub(super) kind: Kind,
    pub(super) message: String,
    pub(super) author_harness: Option<String>,
    #[serde(default)]
    pub(super) paths: Vec<String>,
    pub(super) ttl_seconds: Option<u64>,
    pub(super) request_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Edit {
    pub(super) note_id: String,
    pub(super) author_session_id: String,
    pub(super) kind: Option<Kind>,
    pub(super) message: Option<String>,
    pub(super) paths: Option<Vec<String>>,
    pub(super) ttl_seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Read {
    pub(super) question_id: Option<String>,
    pub(super) reader_session_id: String,
    #[serde(flatten)]
    pub(super) filter: Filter,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Answer {
    pub(super) question_id: String,
    pub(super) answerer_session_id: String,
    pub(super) answer: String,
    pub(super) close: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Note {
    pub(super) id: String,
    pub(super) kind: Kind,
    pub(super) scope: Scope,
    pub(super) message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) host_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cwd: Option<String>,
    pub(super) paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) author_harness: Option<String>,
    pub(super) author_session_id: String,
    pub(super) created_at: String,
    pub(super) updated_at: String,
    pub(super) expires_at: String,
    #[serde(flatten)]
    pub(super) question: Question,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Question {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) read_by: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) read_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) claimed_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) answer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) answered_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) answered_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) closed_at: Option<String>,
}

/// Authorization comes from the transport. A session name in arguments is
/// only attribution unless a verified session binding is available.
pub struct Actor<'a> {
    pub principal: &'a str,
    pub session: Option<&'a str>,
    pub local_host: &'a str,
}

impl Actor<'_> {
    pub(super) fn attributed<'a>(&self, supplied: &'a str) -> Result<&'a str> {
        let supplied = required(supplied, 256)?;
        if self.session.is_some_and(|session| session != supplied) {
            return Err(Error("caller_identity_mismatch"));
        }
        Ok(supplied)
    }
}
