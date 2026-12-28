//! Lease queue data types: entries, queue state, operations, and the compatibility request.

use crate::domain::lease_holder::HolderInfo;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub queue_id: String,
    pub session_id: String,
    pub enqueued_at: u64,
    pub ttl: u64,
    #[serde(default)]
    pub(super) heartbeat_at: Option<u64>,
    #[serde(default)]
    pub(super) granted_at: Option<u64>,
    #[serde(default)]
    pub(super) attempts: u8,
    #[serde(default)]
    pub(super) retry_at: Option<u64>,
    /// Asked by an agent that went on to other work: it keeps its place without
    /// asking again. Release tooling asks again while it waits and is not patient.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) patient: bool,
    /// Its turn came, but it has not said yet that it takes the resource.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) offered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<HolderInfo>,
    /// What ends it before its time (`hold`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct Queue {
    pub(super) holder: Option<Entry>,
    pub(super) waiting: VecDeque<Entry>,
}

pub enum Operation {
    Acquire(Entry),
    Heartbeat(String),
    Renew(String, u64),
    Release(String),
    ReleaseExact(String, String),
    /// The reason of a hold has ended: holder, queue id and the condition that was looked at.
    Lift(String, String, String),
    Cancel(String),
    Status,
    TakeNotification(String),
    Confirm(String),
}

/// Compatibility input is local stdin. The old ledger contributes only an
/// initial holder, and an empty .lease file records a completed import.
#[derive(Deserialize)]
pub struct CompatibilityRequest {
    pub(super) resource: String,
    pub(super) action: String,
    pub(super) session: Option<String>,
    pub(super) ttl: u64,
    pub(super) now: u64,
    pub(super) id: String,
    pub(super) legacy: Option<Entry>,
    #[serde(default)]
    pub(super) info: Option<HolderInfo>,
    /// Tell the mailbox when the resource is granted.
    #[serde(default)]
    pub announce: bool,
}

impl CompatibilityRequest {
    pub fn resource(&self) -> &str {
        &self.resource
    }
}
