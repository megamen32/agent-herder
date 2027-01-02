use super::*;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenCodeSessionTime {
    pub created: f64,
    pub updated: f64,
    pub busy: Option<f64>,
    pub idle: Option<f64>,
    pub archived: Option<f64>,
}

impl OpenCodeSessionTime {
    /// OpenCode keeps both transition timestamps after a turn completes. A
    /// session that never ran a turn has neither, and is idle: otherwise a
    /// freshly created session could never receive its first prompt.
    pub fn is_busy(&self) -> Option<bool> {
        match (self.busy, self.idle) {
            (Some(busy), Some(idle)) => Some(busy > idle),
            (Some(_), None) => Some(true),
            (None, Some(_)) | (None, None) => Some(false),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenCodeSession {
    pub address: SessionAddress,
    pub title: Option<String>,
    pub parent_session_id: Option<String>,
    pub project_id: String,
    pub outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_permission: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub time: OpenCodeSessionTime,
    pub directory: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenCodeSessionPage {
    pub sessions: Vec<OpenCodeSession>,
    pub previous: Option<String>,
    pub next: Option<String>,
}

/// Verified native metadata for the requested IDs. `complete` means all
/// requested IDs were found; partial results retain the verified rows.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeSearchInventory {
    pub sessions: Vec<OpenCodeSession>,
    pub complete: bool,
}

/// One native OpenCode message projected without inventing turn links.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeMessage {
    pub id: String,
    pub parent_id: Option<String>,
    /// Native input ownership; absent when the runner did not report it.
    pub input_message_ids: Option<Vec<String>>,
    pub execution_turn_id: Option<String>,
    pub model: Option<String>,
    pub role: String,
    pub text: String,
    pub created: f64,
    pub completed: Option<f64>,
    pub partial: Option<bool>,
    pub phase: Option<&'static str>,
    pub running_tool: bool,
    pub activity: f64,
    pub error: Option<serde_json::Value>,
}

/// A bounded page returned by the native message-history route.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenCodeSessionMessages {
    pub session_id: String,
    pub messages: Vec<OpenCodeMessage>,
    #[serde(skip)]
    pub complete: bool,
    pub previous: Option<String>,
    pub next: Option<String>,
}

/// A reader whose identity and endpoint are fixed by its OpenCode connection.
#[derive(Debug, Clone)]
pub struct OpenCodeSessionReader {
    pub(super) connection: OpenCodeConnection,
}
