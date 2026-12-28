//! What an item of the hand-out tried: the lessons its workers read, the
//! fitting ones they did not, and how the work went. Kept on the item, so that
//! a later change of the lessons does not change what was tried.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trial {
    /// Lessons as `topic/id`.
    #[serde(default)]
    pub with: Vec<String>,
    #[serde(default)]
    pub without: Vec<String>,
    /// How many times a worker had to be asked again.
    #[serde(default)]
    pub again: u32,
    /// Time in work so far, without the waits between two workers.
    #[serde(default)]
    pub worked_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    /// None while it is not known how it ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<bool>,
}
