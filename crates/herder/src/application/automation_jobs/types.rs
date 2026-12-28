//! Persisted job records and their serde shapes.

use serde::{Deserialize, Serialize};
use std::{io, sync::Arc};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Waiting,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl JobState {
    pub fn terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRecord {
    pub id: String,
    pub kind: String,
    pub request_key: String,
    pub state: JobState,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub owner_session_id: Option<String>,
    pub progress: u8,
    pub status_message: Option<String>,
    pub result: Option<serde_json::Value>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    pub error: Option<String>,
}

/// A copy shares its jobs; a change copies the one job it touches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Store {
    pub(super) jobs: Vec<Arc<JobRecord>>,
}

#[derive(Debug)]
pub(super) struct UnconfirmedPublication(pub(super) io::Error);
impl std::fmt::Display for UnconfirmedPublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "job publication is visible but durability is unconfirmed: {}", self.0)
    }
}
impl std::error::Error for UnconfirmedPublication {}

pub(crate) fn publication_unconfirmed(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|source| source.is::<UnconfirmedPublication>())
}
