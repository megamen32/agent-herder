//! One message of a chat as the page and the stream give it.
use super::{BrowserFile, Role};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct NormalizedMessage {
    pub id: String,
    pub role: Role,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<BrowserFile>,
    pub create_time: Option<f64>,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(rename = "completionStatus", skip_serializing_if = "Option::is_none")]
    pub completion_status: Option<String>,
    #[serde(rename = "endTurn", skip_serializing_if = "Option::is_none")]
    pub end_turn: Option<bool>,
    /// Whether the turn this answer ends called a tool. `None`: the read does not know.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "super::turn_calls::from_row")]
    pub tools: Option<bool>,
}
