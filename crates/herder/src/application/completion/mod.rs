//! One durable outbox row per child and turn. The row is inserted before I/O.
//! A versioned lease separates a bounded send from its durable acknowledgment.
use crate::{
    domain::{address::SessionRef, completion::ChildCompletion},
    store::{Writer, intents::SettingAdmission},
};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod bundle;
mod decide;
mod discovery;
pub use discovery::tracked_callback_rows;
mod deliver;
mod engine;
mod index;
pub(crate) use index::index_outbox;
mod lease;
mod schedule;
pub(crate) use schedule::next_delivery;
mod routes;
mod recorded;
mod status;
pub use status::session_callbacks;
mod stale;
mod stale_apply;
mod types;

#[cfg(test)]
mod delivery_tests;
#[cfg(test)]
mod tests;

pub use decide::outbox_key;
pub use recorded::{recorded_key,recorded_keys};
use recorded::{decode_record,record_matches_key};
pub use deliver::{CALLBACK_ROUTE_REFUSED, OutboxStore, deliver_due, deliver_due_if, outbox_for_child, outbox_status, pending_callback_rows};
pub use stale::{
    STALE_REASON, StaleClose, StalePlan, StalePolicy, StaleReason, StaleRow, plan_stale,
    read_rows, stale_report,
};
pub use stale_apply::{ApplyPolicy, ApplyTally, CloseOutcome, apply_plan};
pub use routes::{
    CallbackRoute, callback_descriptor, callback_message_prefix, callback_route,
    configure_callback_delivery, configure_parent_probe, extend_callback_delivery, harness_serves,
    owner_checked, pending, ParentProbe,
};
pub use types::{
    Admission, CompletionCore, Lease, OutboxError, OutboxItem, ParentSink, ParentSinkError,
    STORED_SEND_REFUSED,
};

use decide::*;
use types::*;
