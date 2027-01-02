//! The values a runner swap replaces as one unit. A reader takes an Arc snapshot, so it never
//! sees the methods of one runner with the process or side of another.
use super::{AhapClient, AhapConfig, side::Side};
use serde_json::Value;
use std::{
    collections::HashSet,
    sync::{Arc, PoisonError, atomic::AtomicBool},
};

#[derive(Clone)]
pub(super) struct Live {
    pub(super) allow_owner_question_events:bool,
    pub(super) config: AhapConfig,
    pub(super) methods: HashSet<String>,
    pub(super) capabilities: Arc<Value>,
    pub(super) protocol_version: Option<String>,
    pub(super) build_version: Option<String>,
    pub(super) concurrent_reads: bool,
    pub(super) side: Arc<Side>,
    /// Whether this runner was asked for its public list before. A new runner starts with a new mark.
    pub(super) listed: Arc<AtomicBool>,
}

impl AhapClient {
    pub(super) fn live(&self) -> Arc<Live> {
        self.live
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn publish(&self, live: Live) {
        *self.live.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(live);
    }
}
