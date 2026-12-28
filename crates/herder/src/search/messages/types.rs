use serde::Serialize;
use std::collections::BTreeMap;

pub const MAX_LIMIT: usize = 20;
pub const MAX_AROUND: usize = 3;
pub const SNIPPET_CHARS: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedMessage {
    pub message_id: String,
    pub message_no: u64,
    pub role: String,
    pub text: String,
    pub finished_at: Option<String>,
    pub timestamp_ms: Option<i64>,
    pub is_final: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IndexUpdate {
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub deleted: usize,
    pub state_changed: bool,
}

impl IndexUpdate {
    pub fn changed(&self) -> usize {
        (self.inserted + self.updated + self.deleted).max(usize::from(self.state_changed))
    }
}

pub(crate) const COMPLETE_REVISION: &str = "messages:v2:complete:";
pub(super) const PARTIAL_REVISION: &str = "messages:v2:partial:";
pub(super) const OPAQUE_REVISION: &str = "opaque:v1:";
pub(crate) const QUERY_LIMIT_CODE: &str = "search_query_limit_exceeded";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbering {
    pub next_message_no: u64,
    pub known: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageExcerpt {
    pub message_no: u64,
    pub role: String,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchHit {
    pub message_no: u64,
    pub role: String,
    /// UTF-8 byte length of this eligible message; smaller messages rank first.
    pub score: f64,
    pub snippet: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<MessageExcerpt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastAssistant {
    pub message_no: u64,
    pub text: String,
    /// None means the source proved completion but supplied no timestamp.
    pub finished_at: Option<String>,
}

#[derive(Debug)]
pub enum Error {
    IndexEmpty,
    InvalidQuery,
    InvalidBounds,
    InvalidMessage,
    StaleObservation,
    Sqlite(rusqlite::Error),
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::IndexEmpty => "index_empty",
            Self::InvalidQuery => "invalid_query",
            Self::InvalidBounds => "invalid_arguments",
            Self::InvalidMessage => "invalid_message",
            Self::StaleObservation => "stale_index_observation",
            Self::Sqlite(_) => "search_index_unavailable",
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}
